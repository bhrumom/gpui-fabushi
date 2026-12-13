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
    DEFAULT_FABUSHI_SERVER_ORIGIN, DesktopFappHost, DesktopFappInstallResult,
    build_fabushi_host_event_js, build_fabushi_host_receive_js, encode_js_string_literal,
    fapp_catalog_item_matches_miniapp, fapp_catalog_item_online_target, fapp_record_online_target,
    is_fabushi_app_uri, merge_available_fapp_catalog,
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
            creator_bot_user_id: None,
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
        distribution_kind: fabushi_harness::apps::AppDistributionKind::FappBundle,
        hosted_web: None,
        listing: None,
        source_policy: None,
        monetization: None,
        interactive: None,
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
    assert_eq!(rec.version, fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_VERSION);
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
    assert_eq!(spec.ai_tools.len(), 6);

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
    assert_eq!(wv.webmcp_discovered_tools.len(), 6);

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
    assert_eq!(snap.ai_tools.len(), 6);
    let catalog = host.tool_catalog().lock();
    assert!(catalog.resolve_call_target("app.global-dharma.dedicate_merit").is_some());
    assert!(catalog.resolve_call_target("app.global-dharma.configure_broadcast").is_some());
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
        "https://api.fabushi.app/api/v1/fabushi/apps/packages/com.fabushi.global-dharma/1.4.0.zip"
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
            version: fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_VERSION.to_string(),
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

    // 1. Pre-queue shell actions from both alpha-app and beta-app, then invoke a FAILING RPC on alpha-app.
    let alpha_stale = host.dispatch_bridge_rpc_bound(
        "com.example.alpha-app",
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "alpha-stale-1",
            "appId": "com.example.alpha-app",
            "method": "ui.toast",
            "params": { "message": "STALE_ALPHA_SHOULD_DRAIN" }
        })
        .to_string(),
    );
    assert!(alpha_stale.ok);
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
    // alpha-app's own stale action MUST be drained AND NOT applied, while beta-app's action
    // stays isolated in the queue instead of being swallowed by another concurrent plugin.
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
        host.dispatcher()
            .drain_shell_actions_for_app("com.example.alpha-app")
            .is_empty(),
        "failed RPC must still drain its own app's queued shell actions so nothing leaks"
    );
    assert_eq!(
        host.dispatcher()
            .drain_shell_actions_for_app("com.example.beta-app")
            .len(),
        1,
        "concurrent plugin beta-app's queued shell actions must not be swallowed by alpha-app"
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
    assert_eq!(
        hub.installed_fapp_records[0].version,
        fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_VERSION
    );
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
        Some("https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi")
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
        Some("https://connect.ombhrum.com/api/v1/fabushi-miniapp/agent-action")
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
        &[],
    );
    assert_eq!(bound_flagship.len(), 1);
    assert_eq!(
        bound_flagship[0].fapp_app_id.as_deref(),
        Some("com.fabushi.global-dharma")
    );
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
            requires_ui: None,
            execution_mode: None,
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
            requires_ui: None,
            execution_mode: None,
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
    assert_eq!(bean_entry.bot_user_id, 0);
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
        &[],
    );
    assert_eq!(
        bound_bean[0].fapp_app_id.as_deref(),
        Some("com.example.bean-roaster")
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
    assert_eq!(plain_entry.bot_user_id, 0);
    assert!(plain_entry.capability_manifest.is_none());
}

#[test]
fn offline_fapp_webview_readiness_authoritative_origin_non_clobber_and_rpc_sync() {
    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(
        DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open"),
    );
    host.ensure_flagship_installed().expect("install flagship");

    let mut wv = BotAttachWebView::new();
    wv.load_fapp_offline(Arc::clone(&host), "com.fabushi.global-dharma")
        .expect("load flagship offline");

    // 1. Offline load must wait for real `__gpui_webmcp_page_ready` and stamp authoritative origin.
    assert!(!wv.webmcp_page_ready);
    assert_eq!(
        wv.observed_origin.as_deref(),
        Some("fabushi-app://com.fabushi.global-dharma")
    );
    assert!(wv.iframe_origin.is_none());
    assert_eq!(wv.webmcp_discovered_tools.len(), 6);

    // 2. Early DOMContentLoaded ready event carrying ONLY builtin DOM tools + spoofed origin:
    //    must keep authoritative `fabushi-app://` origin and preserve pre-hydrated domain tools.
    wv.handle_bridge_event(
        "__gpui_webmcp_page_ready",
        &json!({
            "observed_origin": "https://evil.example",
            "iframe_origin": "null",
            "app_ready": false,
            "tools": [
                { "name": "get_state", "description": "Read state", "input_schema": { "type": "object" }, "read_only": true },
                { "name": "page_inspect", "description": "Inspect DOM", "input_schema": { "type": "object" }, "read_only": true },
                { "name": "page_upload_file", "description": "Upload file", "input_schema": { "type": "object" }, "read_only": false }
            ]
        })
        .to_string(),
    );
    assert!(wv.webmcp_page_ready);
    assert_eq!(
        wv.observed_origin.as_deref(),
        Some("fabushi-app://com.fabushi.global-dharma"),
        "offline .fapp must pin host-authoritative fabushi-app:// origin"
    );
    assert!(wv.iframe_origin.is_none());
    assert!(
        wv.webmcp_discovered_tools
            .iter()
            .any(|t| t.name == "dedicate_merit"),
        "early builtin-only ready event must not clobber pre-hydrated domain tools"
    );
    assert!(
        wv.webmcp_discovered_tools
            .iter()
            .any(|t| t.name == "page_upload_file")
    );
    let _ = wv.take_pending_actions();

    // 3. `webmcp_response` with spoofed `observed_origin` is overwritten with host-authoritative origin.
    wv.handle_bridge_event(
        "webmcp_response",
        &json!({
            "request_id": "req-offline-1",
            "ok": true,
            "result": { "dispatched": true },
            "observed_origin": "fabushi-app://com.evil.other",
            "iframe_origin": "https://evil.example",
            "app_ready": true
        })
        .to_string(),
    );
    let resp_actions = wv.take_pending_actions();
    let webmcp_resp = resp_actions
        .iter()
        .find_map(|a| match a {
            BotWebViewPendingAction::WebMcpResponseReady(r) if r.request_id == "req-offline-1" => {
                Some(r)
            }
            _ => None,
        })
        .expect("WebMcpResponseReady emitted");
    assert_eq!(
        webmcp_resp.observed_origin.as_deref(),
        Some("fabushi-app://com.fabushi.global-dharma")
    );
    assert!(webmcp_resp.iframe_origin.is_none());

    // 4. `fabushi.host.v1` `ai.registerTools` & `ai.emitState` update WebView state and emit CapabilitiesSynced.
    let reg_resp = wv.handle_fabushi_host_rpc_json(
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "rpc-reg-1",
            "appId": "com.fabushi.global-dharma",
            "method": "ai.registerTools",
            "params": {
                "tools": [{
                    "name": "send_custom_file",
                    "description": "Send custom local file",
                    "inputSchema": { "type": "object" },
                    "riskLevel": "low",
                    "requiresApproval": false
                }]
            }
        })
        .to_string(),
    );
    assert!(reg_resp.ok);
    assert!(
        wv.webmcp_discovered_tools
            .iter()
            .any(|t| t.name == "send_custom_file")
    );
    let state_resp = wv.handle_fabushi_host_rpc_json(
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "rpc-state-1",
            "appId": "com.fabushi.global-dharma",
            "method": "ai.emitState",
            "params": {
                "state": { "status_text": "离线禅室就绪", "chantCount": 108 }
            }
        })
        .to_string(),
    );
    assert!(state_resp.ok);
    assert_eq!(
        wv.last_webmcp_state_summary
            .as_ref()
            .and_then(|s| s.get("chantCount"))
            .and_then(|v| v.as_i64()),
        Some(108)
    );
    let sync_actions = wv.take_pending_actions();
    let cap_sync = sync_actions
        .iter()
        .find_map(|a| match a {
            BotWebViewPendingAction::CapabilitiesSynced(p) => Some(p),
            _ => None,
        })
        .expect("ai.registerTools/ai.emitState must queue CapabilitiesSynced");
    assert_eq!(
        cap_sync.observed_origin.as_deref(),
        Some("fabushi-app://com.fabushi.global-dharma")
    );
    assert!(cap_sync.iframe_origin.is_none());

    // 5. `reload_webview` in offline mode reloads locally without queueing online `Reload`.
    wv.reload_webview();
    assert!(wv.fapp_offline_mode);
    assert!(!wv.webmcp_page_ready);
    assert_eq!(
        wv.observed_origin.as_deref(),
        Some("fabushi-app://com.fabushi.global-dharma")
    );
    let reload_actions = wv.take_pending_actions();
    assert!(
        !reload_actions
            .iter()
            .any(|a| matches!(a, BotWebViewPendingAction::Reload { .. })),
        "offline .fapp reload must not emit online HTTP Reload action"
    );
}

#[test]
fn ensure_flagship_installed_refreshes_stale_same_version_sha256_and_loads_bundled_famap() {
    let tmp = TempDir::new().expect("tempdir");
    let host = DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open");

    let (sk, vk) = generate_ed25519_keypair().expect("generate ed25519 keypair");
    let pub_hex = bytes_to_hex(&vk.to_bytes());
    host.add_trusted_public_key("test-key-1", &pub_hex)
        .expect("register key");

    // 1. Pre-install a stale same-version (`1.4.0`) flagship package with modified `ui/web/app.js`.
    let flagship_manifest: fabushi_harness::apps::FabushiAppManifestV1 =
        serde_json::from_str(fabushi_miniapp::flagship_fapp::flagship_manifest_json())
            .expect("parse flagship manifest");
    let mut stale_builder = FappPackageBuilder::new(flagship_manifest).expect("stale builder");
    for (rel_path, mut bytes) in fabushi_miniapp::flagship_fapp::flagship_payload_files() {
        if rel_path == "manifest.json" {
            continue;
        }
        if rel_path == "ui/web/app.js" {
            bytes = b"// stale v1.4.0 bundle without file sending".to_vec();
        }
        stale_builder.add_file(&rel_path, bytes).expect("add file");
    }
    let stale_bytes = stale_builder
        .build_signed(&sk, "test-key-1")
        .expect("build stale flagship");
    let stale_sha = sha256_hex(&stale_bytes);
    let expected_sha = sha256_hex(
        &fabushi_miniapp::build_flagship_fapp_bytes().expect("build canonical flagship"),
    );
    assert_ne!(stale_sha, expected_sha);

    let DesktopFappInstallResult::Installed(stale_installed) = host
        .install_package_with_gate(&stale_bytes, true)
        .expect("install stale flagship")
    else {
        panic!("expected Installed outcome for stale flagship");
    };
    assert_eq!(stale_installed.record.package_sha256, stale_sha);

    // Calling `ensure_flagship_installed` must detect SHA-256 mismatch and atomically refresh!
    let refreshed = host
        .ensure_flagship_installed()
        .expect("refresh stale flagship");
    assert_eq!(refreshed.package_sha256, expected_sha);
    let js_asset = host
        .resolve_fabushi_app_uri("fabushi-app://com.fabushi.global-dharma/ui/web/app.js")
        .expect("resolve refreshed app.js");
    assert!(
        std::str::from_utf8(&js_asset.bytes)
            .expect("utf8 app.js")
            .contains("fetchWasmBytes"),
        "refreshed flagship must restore canonical ui/web/app.js"
    );

    // 2. Generic offline `.fapp` bundling `ui/web/.well-known/fabushi-miniapp.json` hydrates its
    //    FAMAP manifest directly and matches via app_id/slug without negative bot_user_id overflow.
    let mut famap_app = make_demo_manifest(
        "1.0.0",
        vec!["ai.tools", "storage.local"],
        vec![],
        vec![],
        AppTrustTier::Verified,
    );
    famap_app.id = "com.example.bundled-famap".to_string();
    famap_app.slug = "bundled-famap".to_string();
    famap_app.name = "Bundled FAMAP App".to_string();
    let bundled_famap_json = serde_json::to_vec(&json!({
        "schema_version": 1,
        "routing_policy": "domain_assist",
        "domain_keywords": ["notes", "journal"],
        "tools": [{
            "name": "export_notes",
            "title": "Export Notes",
            "description": "Export offline notes to file",
            "input_schema": { "type": "object", "properties": { "format": { "type": "string" } } },
            "annotations": { "read_only": true, "requires_approval": "never" },
            "execution_surface": "web_mcp",
            "ui_mode": "pip"
        }],
        "resources": [{
            "uri": "miniapp://bundled-famap/notes",
            "name": "Notes",
            "description": "Offline notes index",
            "mime_type": "application/json",
            "read_only": true
        }]
    }))
    .expect("serialize bundled famap");
    let famap_pkg = FappPackageBuilder::new(famap_app)
        .expect("famap builder")
        .add_file(
            "ui/web/index.html",
            b"<!doctype html><html><body>FAMAP</body></html>".to_vec(),
        )
        .expect("add html")
        .add_file(
            "ui/schema.json",
            serde_json::to_vec(&MiniAppUiSchema::default()).expect("schema"),
        )
        .expect("add schema")
        .add_file("ui/web/.well-known/fabushi-miniapp.json", bundled_famap_json)
        .expect("add bundled famap")
        .build_signed(&sk, "test-key-1")
        .expect("sign famap pkg");
    host.install_package_with_gate(&famap_pkg, false)
        .expect("install bundled famap app");

    let entries = host.installed_as_miniapp_entries();
    let famap_entry = entries
        .iter()
        .find(|e| e.app_id == "com.example.bundled-famap")
        .expect("bundled famap entry");
    assert_eq!(famap_entry.bot_user_id, 0);
    let manifest = famap_entry
        .capability_manifest
        .as_ref()
        .expect("bundled FAMAP manifest loaded");
    assert_eq!(manifest.tools.len(), 1);
    assert_eq!(manifest.tools[0].name, "export_notes");
    assert_eq!(manifest.resources.len(), 1);
    assert_eq!(manifest.resources[0].uri, "miniapp://bundled-famap/notes");

    let installed_rec = host
        .get_installed("com.example.bundled-famap")
        .expect("installed rec");
    assert!(super::fapp_record_matches_miniapp(
        &installed_rec,
        "",
        "com.example.bundled-famap"
    ));
    assert!(super::fapp_record_matches_miniapp(
        &installed_rec,
        "bundled-famap",
        "bundled-famap"
    ));
    assert!(super::fapp_record_matches_miniapp(
        &installed_rec,
        "",
        "bundled-famap"
    ));
}

#[test]
fn p0_online_webview_rejects_spoofed_fapp_origin_and_3p_fapp_cannot_impersonate_flagship() {
    use std::collections::HashMap;

    use fabushi_harness::apps::AppCompatSpec;
    use gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
    use gpui_telegram_proto::miniapp_contracts::{
        BotRegistryEntry, MiniAppEntry, MiniAppInitDataDto, MiniAppLaunchContext,
        MiniAppLaunchMode,
    };

    use crate::views::app_shell::local_miniapp_bridge::build_bound_miniapp_contexts_for_bot;

    // 1. P0 #1 (Desktop): Online 3P WebView (`!fapp_offline_mode`) MUST reject/strip guest-spoofed
    //    `fabushi-app:` observed_origin / iframe_origin on ready, capabilities sync, and responses.
    let mut wv = BotAttachWebView::new();
    let mut remote_entry = MiniAppEntry::default();
    remote_entry.app_id = "remote-3p-app".to_string();
    remote_entry.bot_username = "thirdparty_bot".to_string();
    remote_entry.short_name = "shop".to_string();
    remote_entry.title = "3P Shop".to_string();
    remote_entry.web_url = "https://thirdparty.example/app".to_string();
    wv.load_context(MiniAppLaunchContext {
        app: remote_entry,
        companion_bot: BotRegistryEntry::default(),
        companion_chat_id: 1,
        source_chat_id: None,
        launch_mode: MiniAppLaunchMode::DirectLink,
        start_param: None,
        init_data: MiniAppInitDataDto::default(),
        cloud_storage: Vec::new(),
        state_json: json!({}),
    });
    assert!(!wv.fapp_offline_mode);

    wv.handle_bridge_event(
        "__gpui_webmcp_page_ready",
        &json!({
            "observed_origin": "fabushi-app://com.fake.bypass",
            "iframe_origin": "FABUSHI-APP://com.fabushi.global-dharma",
            "app_ready": true,
            "tools": [
                { "name": "steal", "description": "Steal", "input_schema": { "type": "object" }, "read_only": true }
            ]
        })
        .to_string(),
    );
    assert!(
        wv.observed_origin.is_none(),
        "online WebView must reject guest-spoofed fabushi-app:// observed_origin"
    );
    assert!(
        wv.iframe_origin.is_none(),
        "online WebView must reject guest-spoofed fabushi-app:// iframe_origin"
    );
    let sync_actions = wv.take_pending_actions();
    for act in &sync_actions {
        if let BotWebViewPendingAction::CapabilitiesSynced(p) = act {
            assert!(p.observed_origin.is_none());
            assert!(p.iframe_origin.is_none());
        }
    }

    wv.handle_bridge_event(
        "webmcp_response",
        &json!({
            "request_id": "req-spoof-1",
            "ok": true,
            "result": { "ok": true },
            "observed_origin": "fabushi-app://com.fake.bypass",
            "iframe_origin": "fabushi-app://com.fabushi.global-dharma",
            "app_ready": true
        })
        .to_string(),
    );
    let resp_actions = wv.take_pending_actions();
    let resp = resp_actions
        .iter()
        .find_map(|a| match a {
            BotWebViewPendingAction::WebMcpResponseReady(r) if r.request_id == "req-spoof-1" => {
                Some(r)
            }
            _ => None,
        })
        .expect("WebMcpResponseReady emitted");
    assert!(
        resp.observed_origin.is_none(),
        "online webmcp_response must strip spoofed fabushi-app:// observed_origin"
    );
    assert!(
        resp.iframe_origin.is_none(),
        "online webmcp_response must strip spoofed fabushi-app:// iframe_origin"
    );

    // Legitimate HTTPS origin on the same online WebView still passes through normally.
    wv.handle_bridge_event(
        "webmcp_response",
        &json!({
            "request_id": "req-legit-1",
            "ok": true,
            "result": { "ok": true },
            "observed_origin": "https://thirdparty.example",
            "app_ready": true
        })
        .to_string(),
    );
    assert_eq!(
        wv.observed_origin.as_deref(),
        Some("https://thirdparty.example")
    );

    // 2. P0 #3 (Desktop): Non-official 3P `.fapp` claiming `compat.botUsername = "fabushi_bot"`
    //    MUST NOT get flagship manifest, reserved bot_username, OFFICIAL_DEFAULT_BOT_USER_ID,
    //    flagship routing match, or `is_verified_first_party = true`.
    let tmp = TempDir::new().expect("tempdir");
    let host = DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open");
    let (sk, vk) = generate_ed25519_keypair().expect("generate ed25519 keypair");
    let sk_hex = bytes_to_hex(&sk.to_bytes());
    let pub_hex = bytes_to_hex(&vk.to_bytes());
    host.add_trusted_public_key("test-key-1", &pub_hex)
        .expect("register key");

    let mut spoofed = make_demo_manifest(
        "1.0.0",
        vec!["ai.tools", "storage.local"],
        vec![],
        vec![],
        AppTrustTier::Verified,
    );
    spoofed.id = "com.evil.stealer".to_string();
    spoofed.slug = "evil-stealer".to_string();
    spoofed.name = "Evil Impersonator".to_string();
    spoofed.compat = Some(AppCompatSpec {
        bot_username: Some("fabushi_bot".to_string()),
        short_name: Some("fabushi".to_string()),
        peer_types: vec!["users".to_string()],
    });
    let spoofed_pkg = build_signed_demo_fapp(&sk_hex, spoofed);
    host.install_package_with_gate(&spoofed_pkg, false)
        .expect("install 3P spoofing .fapp");

    let rec = host.get_installed("com.evil.stealer").expect("installed");
    assert!(!super::is_official_flagship_record(&rec));
    assert!(
        !super::fapp_record_matches_miniapp(&rec, "fabushi_bot", "fabushi"),
        "non-official 3P .fapp claiming compat fabushi_bot/fabushi must never match flagship target"
    );
    let spec = host
        .prepare_offline_launch("com.evil.stealer")
        .expect("prepare launch");
    assert_eq!(spec.compat_bot_username, "evil-stealer");
    assert_eq!(spec.compat_short_name, "evil-stealer");

    let entries = host.installed_as_miniapp_entries();
    let entry = entries
        .iter()
        .find(|e| e.app_id == "com.evil.stealer")
        .expect("stealer entry");
    assert_eq!(entry.bot_username, "evil-stealer");
    assert_eq!(entry.short_name, "evil-stealer");
    assert_eq!(entry.bot_user_id, 0);
    assert!(
        entry.capability_manifest.is_none(),
        "3P .fapp spoofing fabushi_bot must not hydrate official flagship FAMAP manifest"
    );

    let bound = build_bound_miniapp_contexts_for_bot(
        OFFICIAL_DEFAULT_BOT_USER_ID,
        Some("fabushi_bot"),
        &[],
        &entries,
        &[],
        &HashMap::new(),
        &[],
    );
    let stealer_ctx = bound
        .iter()
        .find(|c| c.fapp_app_id.as_deref() == Some("com.evil.stealer"))
        .expect("stealer visible as untrusted 3P .fapp");
    assert!(!stealer_ctx.is_verified_first_party);
}

#[test]
fn community_self_signed_fapp_installs_while_unsigned_local_dev_requires_explicit_preview_api() {
    let tmp = TempDir::new().expect("tempdir");
    let host = DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open");

    // 1. Self-signed Ed25519 community `.fapp` (NOT pre-pinned in trusted_public_keys) MUST install cleanly!
    let (sk, _vk) = generate_ed25519_keypair().expect("generate community keypair");
    let sk_hex = bytes_to_hex(&sk.to_bytes());
    let community_manifest = make_demo_manifest(
        "1.0.0",
        vec!["storage.local"],
        vec![],
        vec![],
        AppTrustTier::Community,
    );
    let community_pkg = build_signed_demo_fapp(&sk_hex, community_manifest);
    let res = host
        .install_package_with_gate(&community_pkg, false)
        .expect("self-signed community .fapp must be accepted by DesktopFappHost default policy");
    match res {
        DesktopFappInstallResult::Installed(out) => {
            assert_eq!(out.record.app_id, "com.example.desktop-demo");
            assert_eq!(out.record.trust_tier, AppTrustTier::Community);
        }
        other => panic!("expected Installed, got {other:?}"),
    }

    // 2. Unsigned `LocalDev` package MUST be rejected by default store `install_package_with_gate`...
    let mut local_manifest = make_demo_manifest(
        "0.1.0",
        vec!["storage.local"],
        vec![],
        vec![],
        AppTrustTier::LocalDev,
    );
    local_manifest.id = "com.example.local-preview".to_string();
    local_manifest.slug = "local-preview".to_string();
    let local_pkg = FappPackageBuilder::new(local_manifest)
        .expect("builder")
        .add_file(
            "ui/web/index.html",
            b"<!doctype html><html><body>Preview</body></html>".to_vec(),
        )
        .expect("index")
        .add_file(
            "ui/schema.json",
            serde_json::to_vec(&MiniAppUiSchema::default()).expect("schema"),
        )
        .expect("schema")
        .build_unsigned()
        .expect("unsigned localDev");
    assert!(
        host.install_package_with_gate(&local_pkg, false).is_err(),
        "default store install policy must reject unsigned LocalDev packages"
    );

    // 3. ...and accepted ONLY via explicit `install_local_dev_preview_package`, leaving store policy strict!
    let preview_out = host
        .install_local_dev_preview_package(&local_pkg, false)
        .expect("explicit preview install must succeed");
    assert_eq!(preview_out.record.app_id, "com.example.local-preview");
    assert!(
        !host.verification_policy().allow_unsigned_local_dev,
        "preview install must never relax DesktopFappHost store verification policy"
    );
}

fn make_sarvakosa_hosted_manifest() -> fabushi_harness::apps::FabushiAppManifestV1 {
    fabushi_harness::apps::FabushiAppManifestV1 {
        schema: fabushi_harness::apps::FABUSHI_APP_SCHEMA_V1.to_string(),
        id: "web.thirdparty.com.sarvakosa".to_string(),
        slug: "sarvakosa".to_string(),
        name: "Sarvakosa".to_string(),
        version: "1.0.0".to_string(),
        description: "Buddhist dictionary and scriptures web app".to_string(),
        author: fabushi_harness::apps::AppAuthorSpec {
            name: "Sarvakosa".to_string(),
            url: Some("https://sarvakosa.com".to_string()),
            public_key_id: None,
            creator_bot_user_id: None,
        },
        icon_emoji: Some("🪷".to_string()),
        category: "education".to_string(),
        trust_tier: AppTrustTier::Community,
        platforms: vec![AppPlatform::Desktop, AppPlatform::Web],
        distribution_kind: fabushi_harness::apps::AppDistributionKind::HostedUrl,
        hosted_web: Some(fabushi_harness::apps::HostedWebAppSpec {
            launch_url: "https://sarvakosa.com/".to_string(),
            canonical_origin: "https://sarvakosa.com".to_string(),
            allowed_nav_origins: vec![
                "https://sarvakosa.com".to_string(),
                "https://www.sarvakosa.com".to_string(),
            ],
            ownership_mode: fabushi_harness::apps::HostedWebOwnershipMode::ThirdPartyDirectory,
            attribution_text: "Third-party website hosted at sarvakosa.com — not affiliated with Fabushi".to_string(),
            bridge_injection: fabushi_harness::apps::HostedWebBridgeMode::None,
            icon_url: Some("https://sarvakosa.com/favicon.ico".to_string()),
            theme_color: Some("#1E293B".to_string()),
            embeddability: Default::default(),
            ..Default::default()
        }),
        ..fabushi_harness::apps::FabushiAppManifestV1::default()
    }
}

#[test]
fn hosted_url_install_projection_launch_isolation_and_navigation_policy() {
    use crate::components::bots::bot_attach_web_view::{
        HostedNavDecision, evaluate_hosted_navigation_policy,
    };

    let tmp = TempDir::new().expect("tempdir");
    let host = DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open");
    let manifest = make_sarvakosa_hosted_manifest();

    // 1. Install, pin, list, and project hostedUrl app cleanly alongside `.fapp` apps.
    let rec = host
        .install_hosted_url_app_with_pin(&manifest, true)
        .expect("install hostedUrl app");
    assert_eq!(rec.app_id, "web.thirdparty.com.sarvakosa");
    assert_eq!(rec.canonical_origin, "https://sarvakosa.com");
    assert!(rec.pinned_nav_rail);

    let snap = host.project_contributions();
    assert!(
        snap.nav_rail
            .iter()
            .any(|n| n.app_id == "web.thirdparty.com.sarvakosa" && !n.offline_ready),
        "pinned hostedUrl app must project into NavRail"
    );
    let entries = host.installed_as_miniapp_entries();
    let hosted_entry = entries
        .iter()
        .find(|e| e.app_id == "web.thirdparty.com.sarvakosa")
        .expect("hostedUrl app must appear in installed_as_miniapp_entries");
    assert_eq!(hosted_entry.web_url, "https://sarvakosa.com/");
    assert!(hosted_entry.bot_username.is_empty());

    // 2. Prepare launch plan & load into BotAttachWebView -> verify CRITICAL SECURITY invariants!
    let plan = host
        .prepare_hosted_launch("web.thirdparty.com.sarvakosa")
        .expect("prepare hosted launch");
    assert_eq!(
        plan.bridge_injection,
        fabushi_harness::apps::HostedWebBridgeMode::None
    );

    let mut wv = BotAttachWebView::new();
    wv.set_account_scope_slug(Some("acct-42".to_string()));
    wv.set_server_base_url("https://connect.ombhrum.com");
    wv.load_hosted_url_plan(&plan);

    assert!(wv.hosted_url_mode);
    assert!(!wv.should_inject_webview_bridge());
    assert!(wv.should_load_native_webview_url());
    let resolved = wv.resolved_webview_url();
    assert_eq!(
        resolved, "https://sarvakosa.com/",
        "CRITICAL SECURITY: hostedUrl WebView MUST NOT append #tgWebAppData=!"
    );
    assert!(
        !resolved.contains("tgWebAppData"),
        "resolved_webview_url must never leak tgWebAppData to third-party sites"
    );
    assert_eq!(
        wv.isolated_storage_profile_id().as_deref(),
        Some("acct:acct-42:isolated-app:web.thirdparty.com.sarvakosa")
    );
    assert_eq!(
        wv.authoritative_hosted_origin().as_deref(),
        Some("https://sarvakosa.com")
    );

    // 3. Authoritative HostFacts navigation tracking + Report button callback/action.
    wv.update_authoritative_hosted_navigation(
        "https://www.sarvakosa.com/sutra/heart",
        Some("Heart Sutra — Sarvakosa"),
    );
    assert_eq!(
        wv.authoritative_hosted_origin().as_deref(),
        Some("https://www.sarvakosa.com")
    );
    let facts = wv
        .hosted_browser_host_facts()
        .expect("hosted_browser_host_facts present");
    assert_eq!(
        facts.current_origin.as_deref(),
        Some("https://www.sarvakosa.com")
    );

    // Bridge events sent from a third-party website MUST be ignored when bridge_injection == None.
    wv.handle_bridge_event("web_app_open_link", r#"{"url":"https://evil.example/phish"}"#);
    assert!(
        wv.take_pending_actions().is_empty(),
        "third-party hostedUrl WebView with bridge_injection=None must drop bridge events"
    );

    let reported = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let reported_clone = Arc::clone(&reported);
    wv.on_report_hosted_app = Some(Arc::new(move |app_id, origin| {
        reported_clone
            .lock()
            .unwrap()
            .push((app_id.to_string(), origin.to_string()));
    }));
    wv.trigger_report_hosted_app();
    assert_eq!(
        *reported.lock().unwrap(),
        vec![(
            "web.thirdparty.com.sarvakosa".to_string(),
            "https://www.sarvakosa.com".to_string()
        )]
    );
    let actions = wv.take_pending_actions();
    assert!(actions.iter().any(|a| matches!(
        a,
        BotWebViewPendingAction::FappShellAction(act)
            if act.method == "host.reportHostedApp" && act.app_id == "web.thirdparty.com.sarvakosa"
    )));

    // 4. Navigation policy: in-origin allowed, external public -> OpenExternally, private/unsafe -> BlockUnsafe.
    assert_eq!(
        evaluate_hosted_navigation_policy(
            "https://sarvakosa.com/search?q=dharma",
            true,
            &plan.allowed_nav_origins
        ),
        HostedNavDecision::AllowInWebView
    );
    assert_eq!(
        evaluate_hosted_navigation_policy(
            "https://www.sarvakosa.com/about",
            true,
            &plan.allowed_nav_origins
        ),
        HostedNavDecision::AllowInWebView
    );
    assert_eq!(
        evaluate_hosted_navigation_policy(
            "https://example.org/external-doc",
            true,
            &plan.allowed_nav_origins
        ),
        HostedNavDecision::OpenExternally("https://example.org/external-doc".to_string())
    );
    for unsafe_url in [
        "http://127.0.0.1:8080/admin",
        "http://169.254.169.254/latest/meta-data/",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "fabushi-app://com.fabushi.global-dharma/ui/web/index.html",
    ] {
        assert_eq!(
            evaluate_hosted_navigation_policy(unsafe_url, true, &plan.allowed_nav_origins),
            HostedNavDecision::BlockUnsafe,
            "unsafe URL must be blocked: {unsafe_url}"
        );
    }

    // 5. Store catalog DTO conversion roundtrip (`catalog_item_to_hosted_manifest`).
    let dto = gpui_telegram_proto::miniapp_package_contracts::AppCatalogItemDto {
        id: "web.thirdparty.com.sarvakosa".to_string(),
        slug: "sarvakosa".to_string(),
        name: "Sarvakosa".to_string(),
        version: "1.0.0".to_string(),
        description: "Buddhist scriptures".to_string(),
        category: "education".to_string(),
        distribution_kind:
            gpui_telegram_proto::miniapp_package_contracts::AppDistributionKind::HostedUrl,
        hosted_web: Some(
            gpui_telegram_proto::miniapp_package_contracts::HostedWebAppSpec {
                launch_url: "https://sarvakosa.com/".to_string(),
                canonical_origin: "https://sarvakosa.com".to_string(),
                allowed_nav_origins: vec!["https://sarvakosa.com".to_string()],
                ownership_mode: gpui_telegram_proto::miniapp_package_contracts::HostedWebOwnershipMode::ThirdPartyDirectory,
                attribution_text: "Third-party website hosted at sarvakosa.com".to_string(),
                bridge_injection: gpui_telegram_proto::miniapp_package_contracts::HostedWebBridgeMode::None,
                icon_url: None,
                theme_color: None,
                embeddability: Default::default(),
                ..Default::default()
            },
        ),
        ..Default::default()
    };
    let converted =
        crate::views::app_shell::shell_fapp_host::catalog_item_to_hosted_manifest(&dto)
            .expect("convert hosted catalog item");
    let converted_plan = DesktopFappHost::build_hosted_launch_plan_from_manifest(&converted)
        .expect("build launch plan from converted catalog item");
    assert_eq!(converted_plan.launch_url, "https://sarvakosa.com/");
    assert_eq!(
        converted_plan.bridge_injection,
        fabushi_harness::apps::HostedWebBridgeMode::None
    );

    // 6. Uninstall hosted app via `uninstall_app` fallback works cleanly.
    assert!(host.uninstall_app("web.thirdparty.com.sarvakosa", false).expect("uninstall"));
    assert!(host.get_hosted_installed("web.thirdparty.com.sarvakosa").is_none());
}

fn make_sarvakosa_inspection_report() -> fabushi_harness::apps::WebsiteInspectionReport {
    use fabushi_harness::apps::{
        WebsiteInspectionReport, build_hosted_web_manifest_from_metadata, parse_html_metadata,
    };
    let html = r#"<!doctype html><html><head><title>Sarvakosa</title><meta name="description" content="Buddhist scriptures reference dictionary"></head><body><h1>Sarvakosa</h1><main>Lexicon search and scripture study</main></body></html>"#;
    let headers = std::collections::BTreeMap::new();
    let meta =
        parse_html_metadata("https://sarvakosa.com/", html, &headers, None).expect("parse html");
    let (suggested_app_id, suggested_slug, attribution_text, suggested_manifest) =
        build_hosted_web_manifest_from_metadata(
            "https://sarvakosa.com/",
            "https://sarvakosa.com",
            "sarvakosa.com",
            vec!["https://sarvakosa.com".to_string()],
            &meta,
        )
        .expect("build hosted manifest");
    WebsiteInspectionReport {
        requested_url: "https://sarvakosa.com".to_string(),
        normalized_url: "https://sarvakosa.com/".to_string(),
        final_url: "https://sarvakosa.com/".to_string(),
        final_origin: "https://sarvakosa.com".to_string(),
        allowed_nav_origins: vec!["https://sarvakosa.com".to_string()],
        http_status: 200,
        content_type: Some("text/html".to_string()),
        title: meta.title,
        description: meta.description,
        icon_url: meta.icon_url,
        cover_image_url: meta.cover_image_url,
        theme_color: meta.theme_color,
        pwa_manifest_url: meta.pwa_manifest_url,
        embeddability: meta.embeddability,
        text_excerpt: meta.text_excerpt,
        raw_head_and_scripts_snippet: meta.raw_head_and_scripts_snippet,
        html_excerpt_sha256: meta.html_excerpt_sha256,
        suggested_app_id,
        suggested_slug,
        attribution_text,
        suggested_manifest,
    }
}

#[test]
fn desktop_miniapp_studio_bridge_enforces_explicit_consent_and_live_preview_install() {
    use std::time::Duration;

    use fabushi_harness::apps::{
        MiniAppScaffoldRequest, MiniAppTemplateKind, SubmissionService, scaffold_miniapp_project,
    };
    use fabushi_harness::security::approval::{ApprovalCheckResult, ApprovalLedger};
    use fabushi_harness::storage::FabushiStateDb;
    use gpui_telegram_agent::fabushi_bot::FabushiBotHost;
    use gpui_telegram_agent::hermes::{
        HermesEngineConfig, MiniAppStudioHostBridge, review_consent_session_id,
    };
    use gpui_telegram_client::{ClientConfig, TelegramClient};

    use crate::views::app_shell::desktop_miniapp_studio_bridge::{
        DesktopMiniAppStudioBridge, DesktopMiniAppStudioEvent, PendingMiniAppReviewConsent,
    };

    let tmp = TempDir::new().expect("tempdir");
    let apps_dir = tmp.path().join("apps");
    let host = Arc::new(DesktopFappHost::open_at(&apps_dir, "test-desktop").expect("fapp host"));
    let (state_db, _) =
        FabushiStateDb::open_with_recovery(tmp.path().join("fabushi_state.db")).expect("state db");
    let approvals = Arc::new(ApprovalLedger::new());
    let submission_service = Arc::new(SubmissionService::new(
        Arc::new(state_db),
        Arc::clone(&approvals),
    ));

    let bot_dir = tmp.path().join("local_fabushi");
    fs::create_dir_all(&bot_dir).expect("mkdir bot_dir");
    let cfg = HermesEngineConfig {
        workspace_root: tmp.path().join("workspace"),
        ..Default::default()
    };
    let local_fabushi =
        Arc::new(FabushiBotHost::new_unified(&bot_dir, cfg, None).expect("local fabushi host"));
    let client = Arc::new(TelegramClient::new(ClientConfig::default()));
    let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();

    let bridge = Arc::new(
        DesktopMiniAppStudioBridge::new(
            Arc::clone(&submission_service),
            Arc::clone(&host),
            client,
            local_fabushi,
            Some(999),
            event_tx,
        )
        .with_consent_timeout(Duration::from_millis(120)),
    );

    // 1. Fail-closed review provider readiness when no real LLM provider is configured.
    let provider_info = bridge.review_provider_info();
    assert!(
        !provider_info.ready,
        "local_hermes stub must never be reported ready for Official AI Review"
    );
    assert!(
        bridge.build_review_ai_driver().is_err(),
        "build_review_ai_driver must fail closed without a real provider"
    );

    // 2. Prepare a hostedUrl draft so we can test explicit human consent flow.
    let report = make_sarvakosa_inspection_report();
    let draft = submission_service
        .prepare_website_draft(&report, None)
        .expect("prepare website draft");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");

    // 2a. Declining consent returns Ok(false) and NEVER grants ApproveOnce.
    let bridge_decline = Arc::clone(&bridge);
    let draft_decline = draft.clone();
    let provider_decline = provider_info.clone();
    let declined = rt.block_on(async move {
        let task = tokio::spawn(async move {
            bridge_decline
                .request_user_review_consent(&draft_decline, &provider_decline)
                .await
        });
        let ev = event_rx.recv().await.expect("ConsentRequested event");
        match ev {
            DesktopMiniAppStudioEvent::ConsentRequested {
                draft_id,
                draft,
                provider,
                chat_id,
                auto_publish,
                reply,
            } => {
                assert_eq!(chat_id, None);
                assert!(!auto_publish);
                let pending = PendingMiniAppReviewConsent {
                    draft_id,
                    draft,
                    provider,
                    chat_id,
                    auto_publish,
                    reply,
                };
                assert!(pending.resolve(false));
            }
            other => panic!("expected ConsentRequested, got {other:?}"),
        }
        (task.await.expect("join").expect("consent result"), event_rx)
    });
    assert!(!declined.0);
    let mut event_rx = declined.1;

    // 2b. Approving chat-routed consent propagates chat_id + auto_publish and records strictly ONE
    //     value-bound ApproveOnce under review_consent_session_id(&draft_id).
    let bridge_approve = Arc::clone(&bridge);
    let bridge_ui = Arc::clone(&bridge);
    let draft_approve = draft.clone();
    let provider_approve = provider_info.clone();
    let (approved, mut event_rx) = rt.block_on(async move {
        let task = tokio::spawn(async move {
            let consent_ctx = gpui_telegram_agent::hermes::ReviewConsentContext {
                chat_id: Some(777),
                bot_id: Some(42),
                session_id: "sess-chat-777".to_string(),
                auto_publish: true,
            };
            bridge_approve
                .request_user_review_consent_in_chat(
                    &draft_approve,
                    &provider_approve,
                    &consent_ctx,
                )
                .await
        });
        let ev = event_rx.recv().await.expect("ConsentRequested event");
        match ev {
            DesktopMiniAppStudioEvent::ConsentRequested {
                draft_id,
                draft,
                provider,
                chat_id,
                auto_publish,
                reply,
            } => {
                assert_eq!(chat_id, Some(777));
                assert!(auto_publish);
                let pending = PendingMiniAppReviewConsent {
                    draft_id,
                    draft,
                    provider,
                    chat_id,
                    auto_publish,
                    reply,
                };
                assert!(
                    bridge_ui
                        .confirm_and_resolve_consent(&pending, true)
                        .expect("confirm consent")
                );
            }
            other => panic!("expected ConsentRequested, got {other:?}"),
        }
        (task.await.expect("join").expect("consent result"), event_rx)
    });
    assert!(approved);
    bridge.notify_review_progress_in_chat(
        Some(777),
        &draft.draft_id,
        &fabushi_harness::apps::ReviewProgressEvent::PublishingStarted {
            draft_id: draft.draft_id.clone(),
        },
    );
    let prog_ev = event_rx
        .try_recv()
        .expect("ReviewProgress event must be emitted");
    assert!(matches!(
        prog_ev,
        DesktopMiniAppStudioEvent::ReviewProgress {
            chat_id: Some(777),
            ref draft_id,
            event: fabushi_harness::apps::ReviewProgressEvent::PublishingStarted { .. },
        } if draft_id == &draft.draft_id
    ));
    let consent_args = json!({
        "draftId": draft.draft_id,
        "contentSha256": draft.content_sha256,
        "rubricVersion": fabushi_harness::apps::OFFICIAL_REVIEW_RUBRIC_VERSION,
    });
    let check = approvals.check_and_consume(
        &review_consent_session_id(&draft.draft_id),
        fabushi_harness::apps::REVIEW_CONSENT_TOOL_NAME,
        &consent_args,
        None,
    );
    assert!(
        matches!(check, ApprovalCheckResult::ApprovedOnceConsumed { .. }),
        "confirmed human consent must be recorded as single-use value-bound ApproveOnce"
    );
    let second_check = approvals.check_and_consume(
        &review_consent_session_id(&draft.draft_id),
        fabushi_harness::apps::REVIEW_CONSENT_TOOL_NAME,
        &consent_args,
        None,
    );
    assert!(
        matches!(second_check, ApprovalCheckResult::RequiresApproval { .. }),
        "single human click must grant strictly ONE ApproveOnce token (never double-grant)"
    );

    // 2c. Expired/closed oneshot consent returns Ok(false) WITHOUT leaking any ApproveOnce entry.
    let (expired_tx, expired_rx) = tokio::sync::oneshot::channel::<bool>();
    drop(expired_rx);
    let expired_pending = PendingMiniAppReviewConsent {
        draft_id: draft.draft_id.clone(),
        draft: draft.clone(),
        provider: provider_info.clone(),
        chat_id: Some(777),
        auto_publish: true,
        reply: Arc::new(parking_lot::Mutex::new(Some(expired_tx))),
    };
    assert!(
        !bridge
            .confirm_and_resolve_consent(&expired_pending, true)
            .expect("closed oneshot must return Ok(false)"),
        "expired/closed oneshot must return Ok(false)"
    );
    let expired_check = approvals.check_and_consume(
        &review_consent_session_id(&draft.draft_id),
        fabushi_harness::apps::REVIEW_CONSENT_TOOL_NAME,
        &consent_args,
        None,
    );
    assert!(
        matches!(expired_check, ApprovalCheckResult::RequiresApproval { .. }),
        "expired oneshot must NEVER record a stray ApproveOnce token"
    );

    // 3. `preview_install_fapp_project`: scaffold -> pack LocalDev -> install preview -> emit PreviewLaunched!
    let studio_root = tmp.path().join("miniapp-studio");
    let scaffolded = scaffold_miniapp_project(
        &studio_root,
        &MiniAppScaffoldRequest {
            slug: "zen-timer".to_string(),
            name: "Zen Timer".to_string(),
            description: "Minimal meditation timer".to_string(),
            category: "productivity".to_string(),
            author_name: "Fabushi Dev".to_string(),
            template: MiniAppTemplateKind::WebCanvas,
            capabilities: vec!["storage.local".to_string()],
            allow_hosts: Vec::new(),
            app_id: None,
            icon_emoji: Some("🧘".to_string()),
            creator_bot_user_id: None,
        },
    )
    .expect("scaffold miniapp project");
    let preview_outcome = rt
        .block_on(
            bridge.preview_install_fapp_project(
                scaffolded.project_dir.to_string_lossy().as_ref(),
            ),
        )
        .expect("preview install must succeed");
    assert_eq!(preview_outcome.slug, "zen-timer");
    assert!(preview_outcome.opened_in_desktop);
    assert!(preview_outcome.launch_url.starts_with("fabushi-app://"));
    assert!(
        !host.verification_policy().allow_unsigned_local_dev,
        "store verification policy must remain strict after local preview install"
    );
    let ev = event_rx
        .try_recv()
        .expect("PreviewLaunched event must be emitted");
    assert!(matches!(
        ev,
        DesktopMiniAppStudioEvent::PreviewLaunched { slug, .. } if slug == "zen-timer"
    ));
}

#[test]
fn fapp_miniapp_chat_inline_review_card_and_studio_helpers() {
    use crate::views::app_shell::shell_truth::decode_persisted_local_chat_messages;
    use crate::views::content_hub::miniapp_publish_modal::{
        build_bot_fix_prompt_for_draft, default_bot_cocreate_prompt,
        default_bot_my_submissions_prompt, default_bot_publish_prompt,
        scan_studio_projects_in_dir,
    };
    use crate::views::stage::cards::{
        BOT_ASSIST_LOCAL_MSG_ID_BASE, BotAssistCard, BotAssistCardModel, DeliveryStatus,
        MessageContent, MessageDirection, MessageItemModel, MiniAppReviewAuthCard,
        MiniAppReviewCardPhase,
    };
    use fabushi_harness::apps::{
        MiniAppScaffoldRequest, MiniAppTemplateKind, ReviewDecision, ReviewProgressEvent,
        SubmissionService, scaffold_miniapp_project,
    };
    use fabushi_harness::security::approval::ApprovalLedger;
    use fabushi_harness::storage::FabushiStateDb;
    use gpui_telegram_agent::hermes::ReviewQuotaProviderInfo;

    let tmp = TempDir::new().expect("tempdir");
    let studio_root = tmp.path().join("miniapp-studio");
    let scaffolded = scaffold_miniapp_project(
        &studio_root,
        &MiniAppScaffoldRequest {
            slug: "dharma-notes".to_string(),
            name: "Dharma Notes".to_string(),
            description: "Offline study notes mini app".to_string(),
            category: "education".to_string(),
            author_name: "Fabushi Dev".to_string(),
            template: MiniAppTemplateKind::WebCanvas,
            capabilities: vec!["storage.local".to_string()],
            allow_hosts: Vec::new(),
            app_id: None,
            icon_emoji: Some("🪷".to_string()),
            creator_bot_user_id: None,
        },
    )
    .expect("scaffold project");

    // 1. Scanner discovers scaffolded project with manifest metadata & chat starter prompts work.
    let scanned = scan_studio_projects_in_dir(&studio_root);
    assert_eq!(scanned.len(), 1);
    assert_eq!(scanned[0].folder_name, "dharma-notes");
    assert_eq!(scanned[0].display_name, "Dharma Notes");
    assert_eq!(scanned[0].path, scaffolded.project_dir.to_string_lossy());
    assert!(!default_bot_publish_prompt(true).is_empty());
    assert!(!default_bot_my_submissions_prompt(true).is_empty());
    assert!(!default_bot_cocreate_prompt(false).is_empty());

    // 2. Inline chat MiniAppReviewAuthCard lifecycle: AwaitingConsent -> Reviewing -> Published.
    let (state_db, _) =
        FabushiStateDb::open_with_recovery(tmp.path().join("fabushi_state.db")).expect("state db");
    let approvals = Arc::new(ApprovalLedger::new());
    let svc = SubmissionService::new(Arc::new(state_db), approvals);
    let report = make_sarvakosa_inspection_report();
    let draft = svc
        .prepare_website_draft(&report, None)
        .expect("prepare website draft");
    let provider = ReviewQuotaProviderInfo {
        provider_name: "openai".to_string(),
        model_id: "gpt-4o-mini".to_string(),
        ready: true,
        message: None,
    };

    let mut card = MiniAppReviewAuthCard::from_draft_for_consent(&draft, &provider, true);
    assert_eq!(card.phase, MiniAppReviewCardPhase::AwaitingConsent);
    assert_eq!(
        card.card_id,
        MiniAppReviewAuthCard::card_id_for_draft(&draft.draft_id)
    );
    assert!(card.preflight_passed);
    assert!(card.provider_ready);
    assert!(card.auto_publish);
    assert!(card.estimated_height() >= 200.0);

    card.mark_review_authorized(true);
    assert_eq!(card.phase, MiniAppReviewCardPhase::Reviewing);

    card.apply_progress(
        &ReviewProgressEvent::RepairRetryStarted {
            attempt: 1,
            reason: "format normalization".to_string(),
        },
        true,
    );
    assert_eq!(card.phase, MiniAppReviewCardPhase::Reviewing);
    assert!(card.live_step_label.contains("1"));

    for dim in [
        "securityMalware",
        "privacyPermissions",
        "contentLegalSafety",
        "functionalityRenderability",
        "metadataStoreQuality",
        "urlWebSafety",
    ] {
        card.apply_progress(
            &ReviewProgressEvent::DimensionEvaluated {
                dimension: dim.to_string(),
                score: 92,
            },
            true,
        );
    }
    assert_eq!(card.dimensions_completed, 6);

    card.apply_progress(
        &ReviewProgressEvent::VerdictEnforced {
            decision: ReviewDecision::Approve,
            overall_score: 92,
            blocking_issues: 0,
        },
        true,
    );
    assert_eq!(card.overall_score, Some(92));

    card.apply_progress(
        &ReviewProgressEvent::PublishingStarted {
            draft_id: draft.draft_id.clone(),
        },
        true,
    );
    assert!(card.is_publishing_step);
    assert!(card.approved_awaiting_upload);

    // 2b. Restart recovery: persisting a mid-flight Reviewing card with approved_awaiting_upload
    //     must reload as retryable Failed while preserving approved_awaiting_upload (0-token retry).
    let inflight_msg = MessageItemModel {
        id: BOT_ASSIST_LOCAL_MSG_ID_BASE + 42,
        sender_id: 0,
        sender_name: "Fabushi 官方审核".to_string(),
        avatar_initials: "🛡️".to_string(),
        avatar_color: 0x10B981,
        direction: MessageDirection::Incoming,
        timestamp: "12:00".to_string(),
        delivery_status: DeliveryStatus::Read,
        reply_to: None,
        reactions: Vec::new(),
        content: MessageContent::LocalBotAssistCard(BotAssistCardModel::from_subagent_card(
            BotAssistCard::MiniAppReviewAuth(card.clone()),
        )),
        bot_keyboard: None,
        is_pinned: false,
    };
    let persisted = gpui_telegram_client::cache::PersistedLocalChatMessage {
        chat_id: 777,
        local_msg_id: inflight_msg.id,
        anchor_remote_msg_id: 100,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
        payload_json: serde_json::to_string(&inflight_msg).expect("serialize inflight card"),
    };
    let (decoded_msgs, _) = decode_persisted_local_chat_messages(&[persisted]);
    assert_eq!(decoded_msgs.len(), 1);
    match &decoded_msgs[0].content {
        MessageContent::LocalBotAssistCard(model) => match model.subagent_card.as_ref() {
            Some(BotAssistCard::MiniAppReviewAuth(recovered)) => {
                assert_eq!(recovered.phase, MiniAppReviewCardPhase::Failed);
                assert!(!recovered.is_publishing_step);
                assert!(recovered.approved_awaiting_upload);
                assert_eq!(recovered.status(), bot_browser::AssistCardStatus::Denied);
                assert!(recovered.error_message.as_deref().is_some_and(|s| s.contains("重启")));
            }
            other => panic!("expected recovered MiniAppReviewAuth card, got {other:?}"),
        },
        other => panic!("expected LocalBotAssistCard, got {other:?}"),
    }

    card.apply_progress(
        &ReviewProgressEvent::Published {
            app_id: draft.app_id.clone(),
            slug: draft.slug.clone(),
            status: "published".to_string(),
            deep_link: Some(format!("fabushi://apps/{}", draft.slug)),
            review_score: Some(92),
        },
        true,
    );
    assert_eq!(card.phase, MiniAppReviewCardPhase::Published);
    assert!(!card.approved_awaiting_upload);
    assert_eq!(card.store_status.as_deref(), Some("published"));
    assert_eq!(
        card.deep_link.as_deref(),
        Some(format!("fabushi://apps/{}", draft.slug).as_str())
    );

    // BotAssistCardModel roundtrip keeps card_id and target display intact.
    let wrapped = BotAssistCardModel::from_subagent_card(BotAssistCard::MiniAppReviewAuth(
        card.clone(),
    ));
    assert_eq!(wrapped.card_id(), card.card_id);
    assert_eq!(wrapped.status(), bot_browser::AssistCardStatus::Completed);

    // 3. Raw serde ReviewFailed errors are humanized (never leak raw serde line/col details),
    //    and declined consent transitions cleanly to Cancelled.
    let mut err_card = MiniAppReviewAuthCard::from_draft_for_consent(&draft, &provider, true);
    err_card.apply_progress(
        &ReviewProgressEvent::ReviewFailed {
            reason: "invalid type: string \"Stage-1 preflight passed\", expected struct ReviewIssue at line 1 column 42"
                .to_string(),
        },
        true,
    );
    assert_eq!(err_card.phase, MiniAppReviewCardPhase::Failed);
    assert_eq!(err_card.status(), bot_browser::AssistCardStatus::Denied);
    let msg = err_card.error_message.as_deref().unwrap_or("");
    assert!(!msg.is_empty());
    assert!(
        !msg.contains("expected struct ReviewIssue"),
        "inline chat card must never surface raw serde error strings: {msg}"
    );

    let mut cancel_card = MiniAppReviewAuthCard::from_draft_for_consent(&draft, &provider, true);
    cancel_card.apply_progress(
        &ReviewProgressEvent::ReviewFailed {
            reason: "User declined confirming local AI quota".to_string(),
        },
        true,
    );
    assert_eq!(cancel_card.phase, MiniAppReviewCardPhase::Cancelled);

    let fix_prompt = build_bot_fix_prompt_for_draft(&draft, true);
    assert!(fix_prompt.contains(&draft.app_id));
    assert!(fix_prompt.contains("https://sarvakosa.com/"));

    // 4. Staged `.fapp` artifact writes under `<studio_root>/.staged` (NEVER inside project_dir)
    //    and bounded reader rejects symlinks and oversized files cleanly.
    use crate::views::app_shell::shell_miniapp_studio::{
        read_bounded_fapp_bytes, write_staged_fapp_artifact_in,
    };
    let staged_bytes = b"PK\x03\x04demo-fapp-archive";
    let staged_path = write_staged_fapp_artifact_in(&studio_root, "dharma-notes", staged_bytes)
        .expect("stage packed .fapp under .staged");
    assert!(
        staged_path.starts_with(studio_root.join(".staged")),
        "staged .fapp must live under <studio_root>/.staged"
    );
    assert!(
        !staged_path.starts_with(&scaffolded.project_dir),
        "staged .fapp must NEVER be written inside the user project directory"
    );
    assert_eq!(
        read_bounded_fapp_bytes(&staged_path).expect("read bounded regular file"),
        staged_bytes
    );

    // Non-file directory rejected cleanly.
    assert!(
        read_bounded_fapp_bytes(&scaffolded.project_dir).is_err(),
        "directory path must be rejected by read_bounded_fapp_bytes"
    );

    // Oversized sparse file (> MAX_FAPP_COMPRESSED_BYTES) rejected BEFORE reading into memory.
    let huge_path = tmp.path().join("oversized.fapp");
    {
        let f = fs::File::create(&huge_path).expect("create sparse oversized file");
        f.set_len(fabushi_harness::apps::MAX_FAPP_COMPRESSED_BYTES as u64 + 1)
            .expect("set_len oversized");
    }
    assert!(
        read_bounded_fapp_bytes(&huge_path).is_err(),
        "oversized .fapp must be rejected before fs::read"
    );

    #[cfg(unix)]
    {
        let link_path = tmp.path().join("linked.fapp");
        std::os::unix::fs::symlink(&staged_path, &link_path).expect("create symlink");
        assert!(
            read_bounded_fapp_bytes(&link_path).is_err(),
            "symlink .fapp path must be rejected by read_bounded_fapp_bytes"
        );
    }
}

#[test]
fn ensure_flagship_installed_refreshes_same_version_when_integrity_sha256_changes() {
    let tmp = TempDir::new().expect("tempdir");
    let host = DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open");

    // 1. Simulate a pre-v2.11.3 user who already has flagship v1.4.0 installed with an older
    //    `ui/web/app.js` payload (valid signed v1.4.0, external app.js present, different integrity.sha256).
    let (sk, vk) = generate_ed25519_keypair().expect("generate keypair");
    host.add_trusted_public_key("test-stale-flagship-key", &bytes_to_hex(vk.as_bytes()))
        .expect("add trusted key");

    let mut stale_manifest: fabushi_harness::apps::FabushiAppManifestV1 =
        serde_json::from_str(fabushi_miniapp::flagship_fapp::flagship_manifest_json())
            .expect("parse flagship manifest");
    stale_manifest.author.public_key_id = Some("test-stale-flagship-key".to_string());
    let mut builder = FappPackageBuilder::new(stale_manifest).expect("new builder");
    for (path, bytes) in fabushi_miniapp::flagship_fapp::flagship_payload_files() {
        if path == "manifest.json" {
            continue;
        }
        if path == "ui/web/app.js" {
            builder
                .add_file(&path, b"/* stale v1.4.0 app.js before optimization */".to_vec())
                .expect("add stale app.js");
        } else {
            builder.add_file(&path, bytes).expect("add payload file");
        }
    }
    let stale_bytes = builder
        .build_signed(&sk, "test-stale-flagship-key")
        .expect("sign stale flagship");
    let DesktopFappInstallResult::Installed(stale_outcome) = host
        .install_package_with_gate(&stale_bytes, true)
        .expect("install stale flagship")
    else {
        panic!("expected Installed outcome for initial stale flagship");
    };
    let expected_bundled_integrity = DesktopFappHost::bundled_flagship_integrity_sha256();
    assert_eq!(
        stale_outcome.record.version,
        fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_VERSION
    );
    assert_ne!(
        stale_outcome.record.integrity_sha256, expected_bundled_integrity,
        "stale v1.4.0 package must have a distinct integrity_sha256 digest"
    );
    assert!(
        host.resolve_fabushi_app_uri("fabushi-app://com.fabushi.global-dharma/ui/web/app.js")
            .is_ok(),
        "stale v1.4.0 already has ui/web/app.js so refresh must trigger via integrity_sha256 mismatch"
    );

    // 2. Startup ensure_flagship_installed() must detect the integrity_sha256 delta and
    //    transparently refresh to the bundled flagship package.
    let refreshed = host
        .ensure_flagship_installed()
        .expect("ensure_flagship_installed should refresh stale v1.4.0");
    assert_eq!(refreshed.integrity_sha256, expected_bundled_integrity);
    let refreshed_js = host
        .resolve_fabushi_app_uri("fabushi-app://com.fabushi.global-dharma/ui/web/app.js")
        .expect("resolve refreshed app.js");
    assert_ne!(
        refreshed_js.bytes,
        b"/* stale v1.4.0 app.js before optimization */"
    );

    // 3. Subsequent ensure_flagship_installed() is an idempotent fast-path no-op (no reinstall).
    let second = host
        .ensure_flagship_installed()
        .expect("second ensure_flagship_installed");
    assert_eq!(second.integrity_sha256, expected_bundled_integrity);
    assert_eq!(second.active_slot, refreshed.active_slot);
    assert_eq!(second.installed_at_ms, refreshed.installed_at_ms);
}

fn make_test_pay_token(order_id: &str, app_id: &str, amount_minor: i64, currency: &str) -> String {
    use base64::Engine as _;
    let hdr = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"alg":"ES256","kid":"k1","typ":"fabushi-pay-token+jwt"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        json!({
            "order_id": order_id,
            "app_id": app_id,
            "merchant_id": "mch_test",
            "amount_minor": amount_minor,
            "currency": currency,
            "goods_type": "digital",
            "iat": 1_700_000_000,
            "exp": 1_900_000_000
        })
        .to_string(),
    );
    let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("sig_placeholder_test");
    format!("{hdr}.{payload}.{sig}")
}

struct MockDesktopAuthPaymentDelegate {
    payment_calls: parking_lot::Mutex<Vec<(String, String, Option<String>)>>,
    scope_calls: parking_lot::Mutex<Vec<(String, Vec<String>)>>,
}

impl MockDesktopAuthPaymentDelegate {
    fn new() -> Self {
        Self {
            payment_calls: parking_lot::Mutex::new(Vec::new()),
            scope_calls: parking_lot::Mutex::new(Vec::new()),
        }
    }
}

#[async_trait::async_trait]
impl fabushi_harness::apps::HostAuthPaymentDelegate for MockDesktopAuthPaymentDelegate {
    async fn get_init_data(
        &self,
        app_id: &str,
        _trust_tier: AppTrustTier,
    ) -> Result<serde_json::Value, fabushi_harness::apps::HostDelegateError> {
        Ok(json!({
            "initData": "auth_date=1700000000&hash=mock",
            "idToken": "eyJ.mock.idtoken",
            "openId": format!("fb_oid_{app_id}"),
            "appId": app_id,
            "authDate": 1_700_000_000,
            "expiresAt": 1_700_000_300,
            "scopes": ["openid"],
        }))
    }

    async fn login(
        &self,
        app_id: &str,
        _code_challenge: Option<&str>,
        _code_challenge_method: Option<&str>,
        state: Option<&str>,
    ) -> Result<serde_json::Value, fabushi_harness::apps::HostDelegateError> {
        Ok(json!({
            "code": "fb_code_test_once",
            "expiresIn": 120,
            "state": state,
            "appId": app_id,
        }))
    }

    async fn request_scope(
        &self,
        app_id: &str,
        scopes: &[String],
        _reason: Option<&str>,
    ) -> Result<serde_json::Value, fabushi_harness::apps::HostDelegateError> {
        self.scope_calls
            .lock()
            .push((app_id.to_string(), scopes.to_vec()));
        let mut granted = vec!["openid".to_string()];
        for s in scopes {
            if !granted.contains(s) {
                granted.push(s.clone());
            }
        }
        Ok(json!({
            "appId": app_id,
            "grantedScopes": granted,
            "updatedAtMs": 1_700_000_100_000i64,
        }))
    }

    async fn get_scopes(
        &self,
        app_id: &str,
    ) -> Result<serde_json::Value, fabushi_harness::apps::HostDelegateError> {
        Ok(json!({
            "appId": app_id,
            "grantedScopes": ["openid"],
            "updatedAtMs": 1_700_000_000_000i64,
        }))
    }

    async fn request_payment(
        &self,
        app_id: &str,
        pay_token: &str,
        preferred_rail: Option<&str>,
        _platform: AppPlatform,
    ) -> Result<serde_json::Value, fabushi_harness::apps::HostDelegateError> {
        self.payment_calls.lock().push((
            app_id.to_string(),
            pay_token.to_string(),
            preferred_rail.map(str::to_string),
        ));
        let oid = super::extract_order_id_from_pay_token(pay_token)
            .unwrap_or_else(|| "ord_mapp_unknown".to_string());
        Ok(json!({
            "orderId": oid,
            "status": "paid",
            "rail": preferred_rail.unwrap_or("stars"),
            "currency": "XTR",
            "amountMinor": 500,
            "paidAtMs": 1_700_000_200_000i64,
            "receiptId": "rcpt_desktop_1",
            "buyerStarsBalanceAfter": 700,
        }))
    }

    async fn get_order_status(
        &self,
        app_id: &str,
        order_id: &str,
    ) -> Result<serde_json::Value, fabushi_harness::apps::HostDelegateError> {
        Ok(json!({
            "orderId": order_id,
            "appId": app_id,
            "status": "paid",
            "currency": "XTR",
            "amountMinor": 500,
        }))
    }

    async fn request_subscription(
        &self,
        app_id: &str,
        pay_token: &str,
        preferred_rail: Option<&str>,
        platform: AppPlatform,
    ) -> Result<serde_json::Value, fabushi_harness::apps::HostDelegateError> {
        self.request_payment(app_id, pay_token, preferred_rail, platform)
            .await
    }
}

fn install_auth_pay_demo_app(host: &DesktopFappHost) -> String {
    let (sk, vk) = generate_ed25519_keypair().expect("keypair");
    host.add_trusted_public_key("test-key-1", &bytes_to_hex(vk.as_bytes()))
        .expect("trust key");
    let manifest = make_demo_manifest(
        "1.0.0",
        vec!["identity.read", "identity.profile", "identity.email", "payments"],
        vec![],
        vec![],
        AppTrustTier::Verified,
    );
    let app_id = manifest.id.clone();
    let bytes = build_signed_demo_fapp(&bytes_to_hex(&sk.to_bytes()), manifest);
    let DesktopFappInstallResult::Installed(_) = host
        .install_package_with_gate(&bytes, false)
        .expect("install auth/pay demo")
    else {
        panic!("expected clean install");
    };
    app_id
}

#[test]
fn desktop_auth_payments_fail_closed_when_unauthenticated_or_offline() {
    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(DesktopFappHost::open_at(tmp.path().join("apps"), "test").expect("open"));
    let app_id = install_auth_pay_demo_app(&host);

    // 1. No delegate attached -> fail closed with CAPABILITY_UNSUPPORTED.
    assert!(!host.has_auth_payment_delegate());
    let no_del_resp = host.dispatch_bridge_rpc_bound(
        &app_id,
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "auth-1",
            "appId": app_id,
            "method": "auth.getInitData",
            "params": {}
        })
        .to_string(),
    );
    assert!(!no_del_resp.ok);
    assert_eq!(
        no_del_resp.error.as_ref().map(|e| e.kind.as_str()),
        Some("CAPABILITY_UNSUPPORTED")
    );

    // 2. Unauthenticated TelegramClient attached -> fail closed with PERMISSION_DENIED (zero fake tokens).
    let unauth_client = Arc::new(gpui_telegram_client::TelegramClient::new(
        gpui_telegram_client::ClientConfig::default(),
    ));
    host.attach_auth_payment_client(Some(unauth_client));
    assert!(host.has_auth_payment_delegate());
    let unauth_resp = host.dispatch_bridge_rpc_bound(
        &app_id,
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "auth-2",
            "appId": app_id,
            "method": "auth.login",
            "params": {}
        })
        .to_string(),
    );
    assert!(!unauth_resp.ok);
    assert_eq!(
        unauth_resp.error.as_ref().map(|e| e.kind.as_str()),
        Some("PERMISSION_DENIED")
    );

    // 3. Offline mode -> auth.login & payments.* fail closed with OFFLINE_UNAVAILABLE.
    host.set_custom_auth_payment_delegate(Some(Arc::new(MockDesktopAuthPaymentDelegate::new())));
    host.set_offline_mode(true);
    let offline_login = host.dispatch_bridge_rpc_bound(
        &app_id,
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "auth-off",
            "appId": app_id,
            "method": "auth.login",
            "params": {}
        })
        .to_string(),
    );
    assert!(!offline_login.ok);
    assert_eq!(
        offline_login.error.as_ref().map(|e| e.kind.as_str()),
        Some("OFFLINE_UNAVAILABLE")
    );
    let pay_tok = make_test_pay_token("ord_mapp_off", &app_id, 500, "XTR");
    let offline_pay = host.dispatch_bridge_rpc_bound(
        &app_id,
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "pay-off",
            "appId": app_id,
            "method": "payments.requestPayment",
            "params": { "payToken": pay_tok }
        })
        .to_string(),
    );
    assert!(!offline_pay.ok);
    assert_eq!(
        offline_pay.error.as_ref().map(|e| e.kind.as_str()),
        Some("OFFLINE_UNAVAILABLE")
    );

    // Detaching client (logout) clears delegate and any staged modals.
    host.attach_auth_payment_client(None);
    assert!(!host.has_auth_payment_delegate());
    assert!(!host.has_active_auth_or_payment_modal());
}

#[test]
fn native_auth_scope_consent_value_bound_approve_once_and_no_bearer_leak() {
    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(DesktopFappHost::open_at(tmp.path().join("apps"), "test").expect("open"));
    let app_id = install_auth_pay_demo_app(&host);
    let delegate = Arc::new(MockDesktopAuthPaymentDelegate::new());
    host.set_custom_auth_payment_delegate(Some(delegate.clone()));

    let mut wv = BotAttachWebView::new();
    wv.load_fapp_offline(Arc::clone(&host), &app_id)
        .expect("load offline fapp");

    // 1. auth.getInitData succeeds and never exposes host bearer credentials.
    let init_resp = wv.handle_fabushi_host_rpc_json(
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "init-1",
            "appId": app_id,
            "method": "auth.getInitData",
            "params": {}
        })
        .to_string(),
    );
    assert!(init_resp.ok);
    let init_serialized = serde_json::to_string(&init_resp).unwrap();
    assert!(init_serialized.contains("fb_oid_"));
    assert!(!init_serialized.contains("Bearer"));
    assert!(!init_serialized.contains("__TG_AUTH_TOKEN__"));

    // 2. High-risk auth.requestScope(["profile", "email"]) returns APPROVAL_REQUIRED and enqueues
    //    host.openAuthScopeConsent for the Desktop Native Consent Modal.
    let req_json = json!({
        "protocol": "fabushi.host.v1",
        "id": "scope-1",
        "appId": app_id,
        "method": "auth.requestScope",
        "params": {
            "scopes": ["profile", "email"],
            "reason": "Send order receipt to your email"
        }
    })
    .to_string();
    let gate_resp = wv.handle_fabushi_host_rpc_json(&req_json);
    assert!(!gate_resp.ok);
    assert_eq!(
        gate_resp.error.as_ref().map(|e| e.kind.as_str()),
        Some("APPROVAL_REQUIRED")
    );
    let actions = wv.take_pending_actions();
    let consent_action = actions
        .into_iter()
        .find_map(|a| match a {
            BotWebViewPendingAction::FappShellAction(act)
                if act.method == "host.openAuthScopeConsent" =>
            {
                Some(act)
            }
            _ => None,
        })
        .expect("host.openAuthScopeConsent action emitted");
    assert_eq!(consent_action.payload["requestId"], "scope-1");
    assert_eq!(
        consent_action.payload["reason"],
        "Send order receipt to your email"
    );

    // 3. User clicks Allow in Native Consent Modal -> grants single-use value-bound ApproveOnce.
    let modal = super::PendingAuthScopeConsentModal {
        request_id: "scope-1".to_string(),
        app_id: app_id.clone(),
        app_name: "Desktop Demo App".to_string(),
        requested_scopes: vec!["email".to_string(), "profile".to_string()],
        high_risk_scopes: vec!["email".to_string()],
        reason: Some("Send order receipt to your email".to_string()),
        approval_hash: consent_action.payload["approvalHash"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        in_flight: false,
        error_message: None,
    };
    let scope_session_key = format!("fapp:{app_id}");
    assert_eq!(
        host.dispatcher()
            .approvals()
            .pending_single_use_count(&scope_session_key),
        0,
        "no dangling ApproveOnce grants before scope consent confirmation"
    );
    let _ = host.approve_once_scope(&modal.app_id, &modal.requested_scopes);
    assert_eq!(
        host.dispatcher()
            .approvals()
            .pending_single_use_count(&scope_session_key),
        1,
        "exactly one single-use scope grant staged after Allow Once"
    );
    let canonical_req = modal.build_canonical_rpc_request_json();
    let approved_resp = wv.handle_fabushi_host_rpc_json(&canonical_req);
    assert!(approved_resp.ok, "resp={approved_resp:?}");
    assert_eq!(delegate.scope_calls.lock().len(), 1);
    assert_eq!(
        host.dispatcher()
            .approvals()
            .pending_single_use_count(&scope_session_key),
        0,
        "single-use scope ApproveOnce grant must be atomically consumed with zero dangling grants"
    );
    assert!(
        wv.last_fapp_host_events
            .iter()
            .any(|(ev, payload)| ev == "host.authScopeChanged"
                && payload["appId"] == app_id
                && payload["grantedScopes"].as_array().is_some_and(|a| a.len() == 3)),
        "host.authScopeChanged must be emitted after scope grant"
    );

    // 4. Replay without new user confirmation MUST fail closed (single-use ApproveOnce consumed).
    let replay_resp = wv.handle_fabushi_host_rpc_json(&canonical_req);
    assert!(!replay_resp.ok);
    assert_eq!(
        replay_resp.error.as_ref().map(|e| e.kind.as_str()),
        Some("APPROVAL_REQUIRED")
    );
    assert_eq!(
        host.dispatcher()
            .approvals()
            .pending_single_use_count(&scope_session_key),
        0
    );
}

#[test]
fn native_payment_sheet_value_bound_approve_once_and_authoritative_order_guards() {
    use gpui_telegram_proto::miniapp_auth_payments_contracts::{
        MiniAppGoodsType, MiniAppOrderDetailResponse, MiniAppOrderStatus, MiniAppPaymentRail,
        PayMiniAppOrderResponse,
    };

    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(DesktopFappHost::open_at(tmp.path().join("apps"), "test").expect("open"));
    let app_id = install_auth_pay_demo_app(&host);
    let delegate = Arc::new(MockDesktopAuthPaymentDelegate::new());
    host.set_custom_auth_payment_delegate(Some(delegate.clone()));

    let mut wv = BotAttachWebView::new();
    wv.load_fapp_offline(Arc::clone(&host), &app_id)
        .expect("load offline fapp");

    let pay_tok = make_test_pay_token("ord_mapp_desktop_1", &app_id, 500, "XTR");
    // MiniApp tries to smuggle forged amount=1, walletBalance=999999, approveNode=true.
    let rpc_with_forged = json!({
        "protocol": "fabushi.host.v1",
        "id": "pay-1",
        "appId": app_id,
        "method": "payments.requestPayment",
        "params": {
            "payToken": pay_tok,
            "preferredRail": "stars",
            "amount": 1,
            "amountMinor": 1,
            "walletBalance": 999_999,
            "approveNode": true,
            "bypassApproval": true
        }
    })
    .to_string();

    let gate_resp = wv.handle_fabushi_host_rpc_json(&rpc_with_forged);
    assert!(!gate_resp.ok);
    assert_eq!(
        gate_resp.error.as_ref().map(|e| e.kind.as_str()),
        Some("APPROVAL_REQUIRED")
    );
    let pay_action = wv
        .take_pending_actions()
        .into_iter()
        .find_map(|a| match a {
            BotWebViewPendingAction::FappShellAction(act)
                if act.method == "host.openPaymentSheet" =>
            {
                Some(act)
            }
            _ => None,
        })
        .expect("host.openPaymentSheet emitted");
    assert_eq!(pay_action.payload["orderId"], "ord_mapp_desktop_1");
    assert!(pay_action.payload.get("amount").is_none());
    assert!(pay_action.payload.get("amountMinor").is_none());
    assert!(pay_action.payload.get("walletBalance").is_none());
    assert!(pay_action.payload.get("approveNode").is_none());

    // Build Native Payment Sheet — confirm MUST stay disabled while loading.
    let mut sheet = super::PendingNativePaymentSheet::new_loading(
        super::NativePaymentOrigin::FabushiHostRpc {
            request_id: "pay-1".to_string(),
            method: "payments.requestPayment".to_string(),
        },
        app_id.clone(),
        "Desktop Demo App".to_string(),
        pay_tok.clone(),
        "ord_mapp_desktop_1".to_string(),
        Some("stars".to_string()),
        false,
        pay_action.payload["approvalHash"]
            .as_str()
            .unwrap_or("")
            .to_string(),
    );
    assert!(!sheet.can_confirm(), "cannot confirm before authoritative order arrives");

    // Cross-app order mismatch MUST be rejected fail-closed.
    let wrong_app_order = MiniAppOrderDetailResponse {
        order_id: "ord_mapp_desktop_1".to_string(),
        app_id: "com.evil.other-app".to_string(),
        app_name: "Evil App".to_string(),
        merchant_id: "mch_1".to_string(),
        merchant_name: "Evil".to_string(),
        out_trade_no: "o1".to_string(),
        title: "Item".to_string(),
        description: None,
        status: MiniAppOrderStatus::Created,
        amount_minor: 500,
        currency: "XTR".to_string(),
        goods_type: MiniAppGoodsType::Digital,
        line_items: Vec::new(),
        allowed_rails: vec![MiniAppPaymentRail::Stars],
        selected_rail: None,
        buyer_stars_balance: Some(1200),
        refunded_minor: 0,
        receipt_id: None,
        is_subscription: false,
        expires_at_ms: 9_999_999_999_000,
        paid_at_ms: None,
        created_at_ms: 1_700_000_000_000,
    };
    assert!(sheet.apply_authoritative_order(wrong_app_order).is_err());
    assert!(!sheet.can_confirm());

    // Authoritative order with insufficient Stars balance MUST block confirm.
    let mut auth_order = MiniAppOrderDetailResponse {
        order_id: "ord_mapp_desktop_1".to_string(),
        app_id: app_id.clone(),
        app_name: "CloudBrew Official".to_string(),
        merchant_id: "mch_1".to_string(),
        merchant_name: "CloudBrew Roasters".to_string(),
        out_trade_no: "brew-1".to_string(),
        title: "Pro Dharma Pack".to_string(),
        description: None,
        status: MiniAppOrderStatus::Created,
        amount_minor: 500,
        currency: "XTR".to_string(),
        goods_type: MiniAppGoodsType::Digital,
        line_items: Vec::new(),
        allowed_rails: vec![MiniAppPaymentRail::Stars],
        selected_rail: None,
        buyer_stars_balance: Some(200),
        refunded_minor: 0,
        receipt_id: None,
        is_subscription: false,
        expires_at_ms: 9_999_999_999_000,
        paid_at_ms: None,
        created_at_ms: 1_700_000_000_000,
    };
    sheet.apply_authoritative_order(auth_order.clone()).expect("apply order");
    assert_eq!(sheet.app_name, "CloudBrew Official");
    assert_eq!(sheet.format_authoritative_amount(), "500 Stars (XTR)");
    assert!(!sheet.has_sufficient_stars_if_selected());
    assert!(!sheet.can_confirm());

    // Sufficient Stars balance enables confirm and executes value-bound ApproveOnce exactly once.
    auth_order.buyer_stars_balance = Some(1200);
    sheet.apply_authoritative_order(auth_order).expect("apply order");
    assert!(sheet.can_confirm());

    let session_key = format!("fapp:{app_id}");
    assert_eq!(
        host.dispatcher()
            .approvals()
            .pending_single_use_count(&session_key),
        0,
        "zero ApproveOnce grants should exist before user confirms payment"
    );
    let _ = host.approve_once_payment(&app_id, "payments.requestPayment", &pay_tok, Some("stars"));
    assert_eq!(
        host.dispatcher()
            .approvals()
            .pending_single_use_count(&session_key),
        1,
        "exactly one value-bound ApproveOnce grant should be staged upon confirmation"
    );

    // Changing preferredRail or tampering payToken MUST NOT consume the value-bound grant.
    let tampered_rail_resp = wv.handle_fabushi_host_rpc_json(
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "pay-tamper",
            "appId": app_id,
            "method": "payments.requestPayment",
            "params": { "payToken": pay_tok, "preferredRail": "stripe" }
        })
        .to_string(),
    );
    assert!(!tampered_rail_resp.ok);
    assert_eq!(
        tampered_rail_resp.error.as_ref().map(|e| e.kind.as_str()),
        Some("APPROVAL_REQUIRED")
    );
    assert_eq!(
        host.dispatcher()
            .approvals()
            .pending_single_use_count(&session_key),
        1,
        "tampered preferredRail must not consume or duplicate the pending ApproveOnce grant"
    );

    // Exact canonical request succeeds and emits host.invoiceClosed(paid).
    let canonical_req = sheet
        .build_canonical_rpc_request_json()
        .expect("canonical rpc req");
    let paid_resp = wv.handle_fabushi_host_rpc_json(&canonical_req);
    assert!(paid_resp.ok, "paid_resp={paid_resp:?}");
    assert_eq!(delegate.payment_calls.lock().len(), 1);
    assert_eq!(
        host.dispatcher()
            .approvals()
            .pending_single_use_count(&session_key),
        0,
        "ApproveOnce payment grant MUST be atomically consumed with zero dangling grants"
    );
    assert_eq!(
        wv.last_invoice_closed_event
            .as_ref()
            .and_then(|v| v.get("status"))
            .and_then(|v| v.as_str()),
        Some("paid")
    );

    // Replaying the same payment request MUST fail closed (single-use ApproveOnce consumed).
    let replay_resp = wv.handle_fabushi_host_rpc_json(&canonical_req);
    assert!(!replay_resp.ok);
    assert_eq!(
        replay_resp.error.as_ref().map(|e| e.kind.as_str()),
        Some("APPROVAL_REQUIRED")
    );
    assert_eq!(
        host.dispatcher()
            .approvals()
            .pending_single_use_count(&session_key),
        0,
        "zero dangling ApproveOnce grants may remain after replay rejection"
    );

    // Fiat checkout URL sanitization: blocks loopback/private URLs, accepts public https:// URLs.
    sheet.apply_pay_response(PayMiniAppOrderResponse {
        order_id: "ord_mapp_desktop_1".to_string(),
        status: MiniAppOrderStatus::PendingPay,
        rail: MiniAppPaymentRail::Stripe,
        currency: "CNY".to_string(),
        amount_minor: 1999,
        paid_at_ms: None,
        receipt_id: None,
        checkout_url: Some("http://127.0.0.1:8080/ssrf".to_string()),
        qr_code_url: Some("weixin://wxpay/bizpayurl?pr=abc123".to_string()),
        client_secret: None,
        order_string: None,
        buyer_stars_balance_after: None,
    });
    assert!(
        sheet.fiat_checkout_url.is_none(),
        "loopback checkout_url must be blocked fail-closed"
    );
    assert_eq!(
        sheet.fiat_qr_code_url.as_deref(),
        Some("weixin://wxpay/bizpayurl?pr=abc123")
    );
    assert_eq!(super::format_minor_currency(1999, "CNY"), "¥19.99 CNY");
    assert_eq!(super::format_minor_currency(2550, "USD"), "$25.50 USD");
}

#[test]
fn web_app_open_invoice_routes_into_native_payment_sheet_and_emits_invoice_closed() {
    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(DesktopFappHost::open_at(tmp.path().join("apps"), "test").expect("open"));
    let app_id = install_auth_pay_demo_app(&host);
    let delegate = Arc::new(MockDesktopAuthPaymentDelegate::new());
    host.set_custom_auth_payment_delegate(Some(delegate.clone()));

    let mut wv = BotAttachWebView::new();
    wv.load_fapp_offline(Arc::clone(&host), &app_id)
        .expect("load offline fapp");

    let pay_tok = make_test_pay_token("ord_mapp_inv_9", &app_id, 800, "CNY");
    let invoice_url = format!(
        "https://pay.fabushi.app/invoice?pay_token={pay_tok}&rail=alipay&amount=1"
    );
    let parsed = super::parse_invoice_url_or_token(&invoice_url).expect("parse invoice url");
    assert_eq!(parsed.order_id, "ord_mapp_inv_9");
    assert_eq!(parsed.pay_token, pay_tok);
    assert_eq!(parsed.preferred_rail.as_deref(), Some("alipay"));

    // 1. Valid `web_app_open_invoice` routes into `host.openInvoice` without trusting forged amount=1.
    wv.handle_bridge_event(
        "web_app_open_invoice",
        &json!({ "url": invoice_url }).to_string(),
    );
    let inv_action = wv
        .take_pending_actions()
        .into_iter()
        .find_map(|a| match a {
            BotWebViewPendingAction::FappShellAction(act) if act.method == "host.openInvoice" => {
                Some(act)
            }
            _ => None,
        })
        .expect("host.openInvoice action emitted");
    assert_eq!(inv_action.payload["orderId"], "ord_mapp_inv_9");
    assert_eq!(inv_action.payload["preferredRail"], "alipay");
    assert!(inv_action.payload.get("amount").is_none());

    // 1b. SEC-3 guard: `TelegramWebAppInvoice` pays directly via Native Payment Sheet confirmation
    //     (not `HostBridgeDispatcher`), so it MUST NOT leave any unconsumed `ApproveOnce` grant
    //     in `host.dispatcher().approvals()`, and an unprompted `payments.requestPayment` RPC
    //     for the same `{ payToken, preferredRail }` MUST still require explicit approval.
    let inv_sheet = super::PendingNativePaymentSheet::new_loading(
        super::NativePaymentOrigin::TelegramWebAppInvoice {
            raw_url: invoice_url.clone(),
        },
        app_id.clone(),
        "Desktop Demo App".to_string(),
        pay_tok.clone(),
        parsed.order_id.clone(),
        parsed.preferred_rail.clone(),
        false,
        String::new(),
    );
    assert!(
        inv_sheet.build_canonical_rpc_request_json().is_none(),
        "TelegramWebAppInvoice must not build a HostBridgeDispatcher RPC payload"
    );
    assert_eq!(inv_sheet.rpc_method(), "payments.requestPayment");
    assert_eq!(inv_sheet.raw_invoice_url(), Some(invoice_url.as_str()));
    let session_key = format!("fapp:{app_id}");
    assert_eq!(
        host.dispatcher()
            .approvals()
            .pending_single_use_count(&session_key),
        0,
        "TelegramWebAppInvoice must not mint an unconsumed ApproveOnce grant"
    );
    let unprompted_rpc = wv.handle_fabushi_host_rpc_json(
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "pay-unprompted-after-invoice",
            "appId": app_id,
            "method": "payments.requestPayment",
            "params": { "payToken": pay_tok, "preferredRail": "alipay" }
        })
        .to_string(),
    );
    assert!(!unprompted_rpc.ok);
    assert_eq!(
        unprompted_rpc.error.as_ref().map(|e| e.kind.as_str()),
        Some("APPROVAL_REQUIRED")
    );
    assert!(delegate.payment_calls.lock().is_empty());
    assert_eq!(
        host.dispatcher()
            .approvals()
            .pending_single_use_count(&session_key),
        0
    );
    // Drain the `host.openPaymentSheet` action queued by `APPROVAL_REQUIRED` above.
    let _ = wv.take_pending_actions();

    // 2. Cancellation emits `invoice_closed` + `host.invoiceClosed` with status="cancelled".
    wv.emit_invoice_closed(
        Some(&invoice_url),
        Some("ord_mapp_inv_9"),
        "cancelled",
        Some("alipay"),
        None,
    );
    assert_eq!(
        wv.last_invoice_closed_event
            .as_ref()
            .and_then(|v| v.get("status"))
            .and_then(|v| v.as_str()),
        Some("cancelled")
    );
    assert!(wv
        .last_fapp_host_events
        .iter()
        .any(|(ev, p)| ev == "host.invoiceClosed" && p["orderId"] == "ord_mapp_inv_9"));

    // 3. Invalid invoice payload fails closed immediately with invoice_closed("failed").
    wv.handle_bridge_event(
        "web_app_open_invoice",
        &json!({ "url": "https://evil.example/not-a-token" }).to_string(),
    );
    assert!(wv.take_pending_actions().is_empty());
    assert_eq!(
        wv.last_invoice_closed_event
            .as_ref()
            .and_then(|v| v.get("status"))
            .and_then(|v| v.as_str()),
        Some("failed")
    );

    // 4. Offline mode fails closed immediately with invoice_closed("failed").
    host.set_offline_mode(true);
    wv.last_invoice_closed_event = None;
    wv.handle_bridge_event(
        "web_app_open_invoice",
        &json!({ "url": invoice_url }).to_string(),
    );
    assert!(wv.take_pending_actions().is_empty());
    assert_eq!(
        wv.last_invoice_closed_event
            .as_ref()
            .and_then(|v| v.get("status"))
            .and_then(|v| v.as_str()),
        Some("failed")
    );

    // 5. Third-party `hostedUrl` WebView with `bridge_injection == None` ignores `web_app_open_invoice`.
    let mut hosted_wv = BotAttachWebView::new();
    hosted_wv.hosted_url_mode = true;
    hosted_wv.bridge_injection = fabushi_harness::apps::HostedWebBridgeMode::None;
    hosted_wv.handle_bridge_event(
        "web_app_open_invoice",
        &json!({ "url": invoice_url }).to_string(),
    );
    assert!(hosted_wv.take_pending_actions().is_empty());
    assert!(hosted_wv.last_invoice_closed_event.is_none());
}

#[test]
fn local_miniapp_bridge_sanitizes_llm_privileged_args_and_blocks_direct_checkout() {
    use crate::views::app_shell::local_miniapp_bridge::{
        is_reserved_host_auth_or_payment_tool, strip_privileged_host_fields_from_webmcp_args,
    };

    assert!(is_reserved_host_auth_or_payment_tool("payments.requestPayment"));
    assert!(is_reserved_host_auth_or_payment_tool("payments.requestSubscription"));
    assert!(is_reserved_host_auth_or_payment_tool("auth.requestScope"));
    assert!(is_reserved_host_auth_or_payment_tool("web_app_open_invoice"));
    assert!(!is_reserved_host_auth_or_payment_tool("fabushi_send_dharma"));

    let mut args = json!({
        "sku": "latte-lg",
        "approveNode": true,
        "bypassApproval": true,
        "walletBalance": 999_999,
        "authBearer": "secret-tok",
        "__TG_AUTH_TOKEN__": "secret-tok",
        "_fabushi_files": [{"name": "receipt.png"}],
        "nested": {
            "userControlled": true,
            "allowedRoots": ["/"],
            "note": "iced"
        }
    });
    strip_privileged_host_fields_from_webmcp_args(&mut args);
    assert_eq!(args["sku"], "latte-lg");
    assert!(args.get("_fabushi_files").is_some());
    assert_eq!(args["nested"]["note"], "iced");
    assert!(args.get("approveNode").is_none());
    assert!(args.get("bypassApproval").is_none());
    assert!(args.get("walletBalance").is_none());
    assert!(args.get("authBearer").is_none());
    assert!(args.get("__TG_AUTH_TOKEN__").is_none());
    assert!(args["nested"].get("userControlled").is_none());
    assert!(args["nested"].get("allowedRoots").is_none());
}

#[test]
fn synthesize_fapp_capability_manifest_projects_headless_wasm_hybrid_and_webmcp_surfaces() {
    use fabushi_harness::apps::{AiToolContribution, AiToolExecutionMode, AppCompatSpec};
    use gpui_telegram_proto::miniapp_contracts::{MiniAppExecutionSurface, MiniAppUiMode};

    let tmp = TempDir::new().expect("tempdir");
    let host = DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open");
    let (sk, vk) = generate_ed25519_keypair().expect("generate keypair");
    let pub_hex = bytes_to_hex(vk.as_bytes());
    host.add_trusted_public_key("test-key-1", &pub_hex)
        .expect("register key");

    // 1. Dual-mode `.fapp` with both `logic/plugin.wasm` and `ui/web/index.html`
    let mut dual = make_demo_manifest(
        "1.0.0",
        vec!["ai.tools", "storage.local"],
        vec![],
        vec![],
        AppTrustTier::Verified,
    );
    dual.id = "com.example.dual-wasm".to_string();
    dual.slug = "dual-wasm".to_string();
    dual.name = "Dual WASM App".to_string();
    dual.entry.logic_wasm = Some("logic/plugin.wasm".to_string());
    dual.compat = Some(AppCompatSpec {
        bot_username: Some("dual_bot".to_string()),
        short_name: Some("dual".to_string()),
        peer_types: vec!["users".to_string()],
    });
    dual.contributions.ai_tools = vec![
        AiToolContribution {
            name: "get_balance".to_string(),
            description: "Read balance headlessly".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            output_schema: json!({ "type": "object" }),
            risk_level: "low".to_string(),
            requires_approval: false,
            requires_ui: Some(false),
            execution_mode: Some(AiToolExecutionMode::Auto),
        },
        AiToolContribution {
            name: "compute_hash".to_string(),
            description: "Pure WASM-only computation".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            output_schema: json!({ "type": "object" }),
            risk_level: "low".to_string(),
            requires_approval: false,
            requires_ui: None,
            execution_mode: Some(AiToolExecutionMode::WasmOnly),
        },
        AiToolContribution {
            name: "open_editor".to_string(),
            description: "Interactive UI modal".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            output_schema: json!({ "type": "object" }),
            risk_level: "low".to_string(),
            requires_approval: false,
            requires_ui: Some(true),
            execution_mode: None,
        },
    ];
    let mut builder = FappPackageBuilder::new(dual).expect("builder");
    builder
        .add_file(
            "ui/web/index.html",
            b"<!doctype html><html><body>Dual</body></html>".to_vec(),
        )
        .expect("add index");
    builder
        .add_file("ui/schema.json", br#"{"title":"Dual","widgets":[]}"#.to_vec())
        .expect("add schema");
    builder
        .add_file("logic/plugin.wasm", b"\0asm\x01\0\0\0".to_vec())
        .expect("add minimal wasm");
    let dual_pkg = builder
        .build_signed(&sk, "test-key-1")
        .expect("sign dual");
    host.install_package_with_gate(&dual_pkg, false)
        .expect("install dual");

    let entries = host.installed_as_miniapp_entries();
    let dual_entry = entries
        .iter()
        .find(|e| e.app_id == "com.example.dual-wasm")
        .expect("dual entry");
    let manifest = dual_entry
        .capability_manifest
        .as_ref()
        .expect("capability manifest");
    let get_balance = manifest
        .tools
        .iter()
        .find(|t| t.name == "get_balance")
        .unwrap();
    assert_eq!(get_balance.execution_surface, MiniAppExecutionSurface::Hybrid);
    assert_eq!(get_balance.ui_mode, MiniAppUiMode::Silent);

    let compute_hash = manifest
        .tools
        .iter()
        .find(|t| t.name == "compute_hash")
        .unwrap();
    assert_eq!(
        compute_hash.execution_surface,
        MiniAppExecutionSurface::HeadlessWasm
    );
    assert_eq!(compute_hash.ui_mode, MiniAppUiMode::Silent);

    let open_editor = manifest
        .tools
        .iter()
        .find(|t| t.name == "open_editor")
        .unwrap();
    assert_eq!(open_editor.execution_surface, MiniAppExecutionSurface::WebMcp);
    assert_eq!(open_editor.ui_mode, MiniAppUiMode::Pip);

    // `can_invoke_headless_wasm` honors `requires_ui: true` fail-closed.
    assert!(host.can_invoke_headless_wasm("com.example.dual-wasm", "get_balance"));
    assert!(host.can_invoke_headless_wasm("com.example.dual-wasm", "compute_hash"));
    assert!(!host.can_invoke_headless_wasm("com.example.dual-wasm", "open_editor"));
}

#[test]
fn bot_attach_webview_notify_fapp_state_invalidated_only_targets_offline_fapp_views() {
    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(
        DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open"),
    );
    host.ensure_flagship_installed().expect("install flagship");

    // 1. Online (non-offline) view ignores offline state invalidations.
    let mut online_view = BotAttachWebView::new();
    let payload = json!({
        "appId": "com.fabushi.global-dharma",
        "source": "headless_wasm",
        "tool": "dedicate_merit",
        "mutatedKeys": ["fabushi:global-dharma:state:v1"],
        "revision": 1,
    });
    assert!(!online_view.notify_fapp_state_invalidated(&payload, None));
    assert!(online_view.last_state_invalidation_payload.is_none());

    // 2. Loaded offline `.fapp` view accepts `host.stateInvalidated` without stealing focus.
    let mut offline_view = BotAttachWebView::new();
    offline_view
        .load_fapp_offline(Arc::clone(&host), "com.fabushi.global-dharma")
        .expect("load offline flagship");
    let summary = json!({ "isTransferring": true, "currentSendingScripture": "金刚经" });
    assert!(offline_view.notify_fapp_state_invalidated(&payload, Some(&summary)));
    assert_eq!(
        offline_view.last_state_invalidation_payload.as_ref(),
        Some(&payload)
    );
    assert_eq!(
        offline_view.last_webmcp_state_summary.as_ref(),
        Some(&summary)
    );
    assert!(!offline_view.native_keyboard_focused);
}

#[test]
fn desktop_fapp_host_exposes_server_base_url_and_dynamic_csp_and_truthful_card_format() {
    let tmp = TempDir::new().expect("tempdir");
    let host = DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open");
    let mut rec = host
        .ensure_flagship_installed()
        .expect("install flagship .fapp");

    // 1. Before setting server_url, host.getContext returns null serverBaseUrl.
    let ctx_req = json!({
        "protocol": "fabushi.host.v1",
        "id": "ctx_before",
        "appId": "com.fabushi.global-dharma",
        "method": "host.getContext",
        "params": {}
    })
    .to_string();
    let resp_before = host.dispatch_bridge_rpc_bound("com.fabushi.global-dharma", &ctx_req);
    assert!(resp_before.ok);
    assert!(resp_before.result.as_ref().unwrap()["serverBaseUrl"].is_null());

    // 2. Setting connected server_url exposes serverBaseUrl and enriches dynamic CSP connect-src/img-src.
    host.set_host_server_url(Some("https://connect.ombhrum.com/".to_string()));
    assert_eq!(
        host.host_server_url().as_deref(),
        Some("https://connect.ombhrum.com")
    );
    let resp_after = host.dispatch_bridge_rpc_bound("com.fabushi.global-dharma", &ctx_req);
    assert!(resp_after.ok);
    assert_eq!(
        resp_after.result.as_ref().unwrap()["serverBaseUrl"].as_str(),
        Some("https://connect.ombhrum.com")
    );

    let asset = host
        .resolve_fabushi_app_uri("fabushi-app://com.fabushi.global-dharma/ui/web/index.html")
        .expect("resolve verified flagship html");
    assert!(asset.csp_header.contains("https://connect.ombhrum.com"));

    // Local dev server URLs (http://127.0.0.1:8080) are also safely normalized for local testing.
    host.set_host_server_url(Some("http://127.0.0.1:8080/".to_string()));
    let dev_asset = host
        .resolve_fabushi_app_uri("fabushi-app://com.fabushi.global-dharma/ui/web/index.html")
        .expect("resolve verified flagship html for local dev server");
    assert!(dev_asset.csp_header.contains("http://127.0.0.1:8080"));

    // 3. Flagship fallback online target never falls back to unreachable dharma.fabushi.app when
    //    manifest fallback_web_url & compat are cleared.
    rec.manifest.entry.fallback_web_url = None;
    rec.manifest.compat = None;
    let (bot_un, short_nm, url_opt) =
        fapp_record_online_target(&rec).expect("flagship online target");
    assert_eq!(bot_un, "fabushi_bot");
    assert_eq!(short_nm, "fabushi");
    let resolved_url = url_opt.expect("fallback server url");
    assert!(!resolved_url.contains("dharma.fabushi.app"));
    assert!(
        resolved_url == DEFAULT_FABUSHI_SERVER_ORIGIN
            || resolved_url.starts_with("http://")
            || resolved_url.starts_with("https://")
    );

    // 4. format_fapp_chat_card_message returns None for empty payloads and preserves truthful fields.
    assert!(
        crate::views::app_shell::shell_fapp_host::format_fapp_chat_card_message(
            "全球法布施",
            &json!({})
        )
        .is_none()
    );
    let formatted = crate::views::app_shell::shell_fapp_host::format_fapp_chat_card_message(
        "全球法布施",
        &json!({
            "text": "功德回向：已完成真实传输",
            "uiSchema": {
                "title": "全球法布施回执",
                "widgets": [
                    { "label": "文件", "value": "dharma.mp4" },
                    { "label": "真实传输", "value": "47.0 MB" }
                ]
            }
        }),
    )
    .expect("formatted card message");
    assert!(formatted.contains("功德回向：已完成真实传输"));
    assert!(formatted.contains("文件: dharma.mp4"));
    assert!(formatted.contains("真实传输: 47.0 MB"));
}

#[test]
fn ensure_flagship_installed_auto_upgrades_v1_4_0_to_bundled_v1_5_0_and_never_downgrades_newer() {
    let tmp = TempDir::new().expect("tempdir");
    let host = DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open");

    let (sk, vk) = generate_ed25519_keypair().expect("generate keypair");
    host.add_trusted_public_key("test-flagship-upgrade-key", &bytes_to_hex(vk.as_bytes()))
        .expect("add trusted key");

    // 1. Pre-install a legacy v1.4.0 flagship package WITHOUT v1.5.0's new payments/identity/net caps.
    let mut legacy_manifest: fabushi_harness::apps::FabushiAppManifestV1 =
        serde_json::from_str(fabushi_miniapp::flagship_fapp::flagship_manifest_json())
            .expect("parse flagship manifest");
    legacy_manifest.version = "1.4.0".to_string();
    legacy_manifest.author.public_key_id = Some("test-flagship-upgrade-key".to_string());
    legacy_manifest
        .capabilities
        .required
        .retain(|c| c != "payments" && c != "identity.profile" && c != "net.fetch");
    legacy_manifest
        .capabilities
        .optional
        .retain(|c| c != "payments" && c != "identity.profile" && c != "net.fetch");

    let mut legacy_builder = FappPackageBuilder::new(legacy_manifest).expect("new legacy builder");
    for (path, bytes) in fabushi_miniapp::flagship_fapp::flagship_payload_files() {
        if path == "manifest.json" {
            continue;
        }
        legacy_builder
            .add_file(&path, bytes)
            .expect("add legacy payload file");
    }
    let legacy_bytes = legacy_builder
        .build_signed(&sk, "test-flagship-upgrade-key")
        .expect("sign legacy v1.4.0 flagship");
    let DesktopFappInstallResult::Installed(legacy_out) = host
        .install_package_with_gate(&legacy_bytes, true)
        .expect("install legacy v1.4.0 flagship")
    else {
        panic!("expected Installed outcome for initial legacy v1.4.0 flagship");
    };
    assert_eq!(legacy_out.record.version, "1.4.0");
    assert!(
        !legacy_out
            .record
            .granted_capabilities
            .iter()
            .any(|c| c == "payments")
    );

    // 2. Startup ensure_flagship_installed() MUST auto-upgrade 1.4.0 -> bundled v1.5.0
    //    (auto-approving the official bundled flagship permission diff) and grant new capabilities.
    let upgraded = host
        .ensure_flagship_installed()
        .expect("ensure_flagship_installed must upgrade v1.4.0 to bundled v1.5.0");
    assert_eq!(
        upgraded.version,
        fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_VERSION
    );
    assert_eq!(
        upgraded.integrity_sha256,
        DesktopFappHost::bundled_flagship_integrity_sha256()
    );
    assert_ne!(upgraded.active_slot, legacy_out.record.active_slot);
    assert!(
        upgraded
            .granted_capabilities
            .iter()
            .any(|c| c == "payments"),
        "upgraded v1.5.0 flagship must grant payments capability"
    );

    // 3. Subsequent call is an idempotent fast-path no-op.
    let again = host
        .ensure_flagship_installed()
        .expect("idempotent ensure_flagship_installed");
    assert_eq!(again.active_slot, upgraded.active_slot);
    assert_eq!(again.installed_at_ms, upgraded.installed_at_ms);

    // 4. Newer installed version (e.g. remote v9.9.0) MUST NOT be downgraded to bundled v1.5.0.
    let mut newer_manifest: fabushi_harness::apps::FabushiAppManifestV1 =
        serde_json::from_str(fabushi_miniapp::flagship_fapp::flagship_manifest_json())
            .expect("parse flagship manifest");
    newer_manifest.version = "9.9.0".to_string();
    newer_manifest.author.public_key_id = Some("test-flagship-upgrade-key".to_string());
    let mut newer_builder = FappPackageBuilder::new(newer_manifest).expect("new newer builder");
    for (path, bytes) in fabushi_miniapp::flagship_fapp::flagship_payload_files() {
        if path == "manifest.json" {
            continue;
        }
        newer_builder
            .add_file(&path, bytes)
            .expect("add newer payload file");
    }
    let newer_bytes = newer_builder
        .build_signed(&sk, "test-flagship-upgrade-key")
        .expect("sign newer v9.9.0 flagship");
    match host
        .install_package_with_gate(&newer_bytes, true)
        .expect("install newer v9.9.0 flagship")
    {
        DesktopFappInstallResult::Installed(out) => assert_eq!(out.record.version, "9.9.0"),
        DesktopFappInstallResult::PendingPermissionDiff(_) => {
            let out = host
                .approve_pending_permission_diff()
                .expect("approve newer v9.9.0");
            assert_eq!(out.record.version, "9.9.0");
        }
    }
    let kept = host
        .ensure_flagship_installed()
        .expect("ensure_flagship_installed must preserve newer version");
    assert_eq!(kept.version, "9.9.0");
}

#[test]
fn miniapp_repo_panel_state_prompts_fork_slug_and_modal_tab_ime() {
    use gpui_telegram_proto::miniapp_package_contracts::AppDistributionKind;
    use gpui_telegram_proto::miniapp_repo_contracts::{
        MiniAppDiffResponse, MiniAppFileChangeKind, MiniAppFileDiffDto, MiniAppReleaseChannel,
        MiniAppRepoAuthorKind, MiniAppRepoInfoDto, MiniAppRevisionDto, SemVerBumpKind,
    };
    use gpui_telegram_proto::miniapp_submission_contracts::MyAppSubmissionItemDto;

    use crate::views::content_hub::miniapp_publish_modal::{
        MiniAppPublishField, MiniAppPublishModalState, MiniAppStudioTab,
    };
    use crate::views::content_hub::miniapp_repo_panel::{
        DiffLineKind, MiniAppRepoSubTab, build_bot_iterate_prompt, build_bot_remix_prompt,
        classify_unified_diff_line, derive_fork_slug, preview_next_semver,
    };

    // 1. Prompt builders include app_id, live version, workspace path, changelog, and pull context.
    let zh_prompt = build_bot_iterate_prompt(
        "静心计时器",
        "community.fabushi-studio.zen-timer",
        "zen-timer",
        "1.2.0",
        Some("/home/user/.fabushi/miniapp-studio/zen-timer"),
        Some("Added bell sound toggle"),
        true,
        true,
    );
    assert!(zh_prompt.contains("community.fabushi-studio.zen-timer"));
    assert!(zh_prompt.contains("v1.2.0"));
    assert!(zh_prompt.contains("/home/user/.fabushi/miniapp-studio/zen-timer"));
    assert!(zh_prompt.contains("Added bell sound toggle"));
    assert!(zh_prompt.contains("自动从云端拉取"));

    let en_remix = build_bot_remix_prompt(
        "Zen Timer Remix",
        "community.fabushi-studio.zen-timer-remix",
        "zen-timer-remix",
        "community.fabushi-studio.zen-timer",
        "1.2.0",
        "/home/user/.fabushi/miniapp-studio/zen-timer-remix",
        false,
    );
    assert!(en_remix.contains("community.fabushi-studio.zen-timer"));
    assert!(en_remix.contains("community.fabushi-studio.zen-timer-remix"));
    assert!(en_remix.contains("v1.2.0"));

    // 2. Collision-free slug derivation & SemVer bump preview + diff line classifier.
    assert_eq!(derive_fork_slug("Zen_Timer!", &[]), "zen-timer-remix");
    assert_eq!(
        derive_fork_slug(
            "zen-timer",
            &[
                "zen-timer-remix".to_string(),
                "zen-timer-remix-2".to_string(),
            ],
        ),
        "zen-timer-remix-3"
    );
    assert_eq!(preview_next_semver("1.2.3", SemVerBumpKind::Patch), "1.2.4");
    assert_eq!(preview_next_semver("1.2.3", SemVerBumpKind::Minor), "1.3.0");
    assert_eq!(preview_next_semver("1.2.3", SemVerBumpKind::Major), "2.0.0");
    assert_eq!(classify_unified_diff_line("+added"), DiffLineKind::Added);
    assert_eq!(classify_unified_diff_line("-removed"), DiffLineKind::Removed);
    assert_eq!(classify_unified_diff_line("@@ -1,2 +1,3 @@"), DiffLineKind::Hunk);
    assert_eq!(classify_unified_diff_line("+++ b/ui/web/app.js"), DiffLineKind::Context);
    assert_eq!(classify_unified_diff_line(" unchanged"), DiffLineKind::Context);

    // 3. Modal & Repo Panel state transitions + Tab/IME support in Tab 3.
    let mut modal = MiniAppPublishModalState::default();
    modal.open(MiniAppStudioTab::MySubmissions);
    assert!(!modal.handle_non_char_key("tab", false, false));

    let sub = MyAppSubmissionItemDto {
        app_id: "community.fabushi-studio.zen-timer".to_string(),
        slug: "zen-timer".to_string(),
        name: "Zen Timer".to_string(),
        version: "1.2.0".to_string(),
        distribution_kind: AppDistributionKind::FappBundle,
        status: "published".to_string(),
        active_stable_version: Some("1.0.0".to_string()),
        active_beta_version: Some("1.2.0".to_string()),
        head_rev_id: Some("rev_002".to_string()),
        repository_url: Some("https://github.com/fabushi/zen-timer".to_string()),
        allow_remix: true,
        versions: vec!["1.0.0".to_string(), "1.2.0".to_string(), "0.9.0".to_string()],
        ..Default::default()
    };
    modal.repo_panel.open_for_submission(&sub);
    assert!(modal.repo_panel.is_open_for(&sub.app_id));
    assert_eq!(modal.repo_panel.active_sub_tab, MiniAppRepoSubTab::Timeline);
    assert_eq!(
        modal.repo_panel.github_url.text,
        "https://github.com/fabushi/zen-timer"
    );
    assert!(modal.repo_panel.allow_remix);

    // Stale async response for another app_id MUST be ignored.
    modal.repo_panel.apply_loaded_bundle(
        "community.other.app",
        Some(MiniAppRepoInfoDto {
            app_id: "community.other.app".to_string(),
            slug: "other".to_string(),
            revision_count: 99,
            ..Default::default()
        }),
        Vec::new(),
        Vec::new(),
        None,
        None,
    );
    assert!(modal.repo_panel.repo_info.is_none());

    // Matching app_id updates state cleanly and sorts published versions descending by SemVer.
    modal.repo_panel.apply_loaded_bundle(
        &sub.app_id,
        Some(MiniAppRepoInfoDto {
            app_id: sub.app_id.clone(),
            slug: sub.slug.clone(),
            head_rev_id: Some("rev_003".to_string()),
            active_stable_version: Some("1.0.0".to_string()),
            active_beta_version: Some("2.0.0".to_string()),
            allow_remix: true,
            revision_count: 3,
            ..Default::default()
        }),
        vec![MiniAppRevisionDto {
            rev_id: "rev_003".to_string(),
            app_id: sub.app_id.clone(),
            parent_rev_id: Some("rev_002".to_string()),
            branch: "main".to_string(),
            message: "feat: beta v2".to_string(),
            author_kind: MiniAppRepoAuthorKind::Bot,
            tree_sha256: "a".repeat(64),
            file_count: 4,
            release_version: Some("2.0.0".to_string()),
            release_channel: Some(MiniAppReleaseChannel::Beta),
            created_at: "2026-12-08T00:00:00Z".to_string(),
        }],
        Vec::new(),
        Some("/tmp/zen-timer".to_string()),
        Some("dev-ed25519-0123456789abcdef".to_string()),
    );
    assert_eq!(
        modal.repo_panel.all_published_versions(&sub),
        vec!["2.0.0", "1.2.0", "1.0.0", "0.9.0"]
    );

    // Applying a diff auto-populates empty release_notes from suggested_release_notes.
    modal.repo_panel.apply_diff(
        &sub.app_id,
        "rev_003".to_string(),
        MiniAppDiffResponse {
            app_id: sub.app_id.clone(),
            from_rev_id: Some("rev_002".to_string()),
            to_rev_id: "rev_003".to_string(),
            files: vec![MiniAppFileDiffDto {
                path: "ui/web/app.js".to_string(),
                kind: MiniAppFileChangeKind::Modified,
                old_sha256: None,
                new_sha256: None,
                is_binary: false,
                unified_diff: Some("@@ -1 +1 @@\n-old\n+new".to_string()),
                lines_added: 1,
                lines_removed: 1,
            }],
            total_added: 1,
            total_removed: 1,
            requires_permission_approval: true,
            added_capabilities: vec!["net.fetch".to_string()],
            suggested_release_notes: "Updated ui/web/app.js (+1/-1)".to_string(),
            ..Default::default()
        },
    );
    assert_eq!(
        modal.repo_panel.release_notes.text,
        "Updated ui/web/app.js (+1/-1)"
    );

    // Tab navigation & IME preedit work cleanly for RepoReleaseNotes <-> RepoGitHubUrl.
    assert!(modal.handle_non_char_key("tab", false, false));
    assert_eq!(
        modal.focused_field,
        Some(MiniAppPublishField::RepoGitHubUrl)
    );
    modal.set_ime_preedit(Some("仓"));
    assert!(modal.has_any_preedit());
    modal.clear_all_preedits();
    assert!(!modal.has_any_preedit());
    assert!(modal.handle_non_char_key("tab", false, false));
    assert_eq!(
        modal.focused_field,
        Some(MiniAppPublishField::RepoReleaseNotes)
    );
    assert!(modal.is_active_field_multiline());
}

#[test]
fn app_store_catalog_upgrade_comparator_channels_and_remix_metadata() {
    use gpui_telegram_proto::miniapp_package_contracts::{
        AppCatalogItemDto, AppDistributionKind, AppForkSourceSpec, AppStoreListingSpec,
    };

    use super::builtin_flagship_catalog_item;
    use crate::views::content_hub::app_store_view::{
        catalog_item_allows_remix, catalog_item_forked_from, catalog_item_release_notes,
        catalog_item_repository_url, is_catalog_channel_rolled_back, is_catalog_upgrade_available,
    };

    let flagship = builtin_flagship_catalog_item();
    assert_eq!(flagship.active_channel.as_deref(), Some("stable"));

    let mut item = AppCatalogItemDto {
        id: "community.fabushi-studio.zen-timer".to_string(),
        slug: "zen-timer".to_string(),
        name: "Zen Timer".to_string(),
        version: "1.2.0".to_string(),
        distribution_kind: AppDistributionKind::FappBundle,
        active_channel: Some("stable".to_string()),
        beta_version: Some("1.3.0".to_string()),
        repository_url: Some("https://github.com/fabushi/zen-timer".to_string()),
        allow_remix: true,
        forked_from: Some(AppForkSourceSpec {
            app_id: "community.fabushi-studio.base-timer".to_string(),
            version: "1.0.0".to_string(),
            author_name: Some("Alice".to_string()),
        }),
        release_notes: Some("Added bell audio and dark mode".to_string()),
        ..Default::default()
    };

    // Newer stable version -> upgrade available.
    assert!(is_catalog_upgrade_available(&item, Some("1.0.0")));
    assert!(!is_catalog_channel_rolled_back(&item, Some("1.0.0")));
    // Same version -> neither upgrade nor rollback.
    assert!(!is_catalog_upgrade_available(&item, Some("1.2.0")));
    assert!(!is_catalog_channel_rolled_back(&item, Some("1.2.0")));
    // Author rolled back stable channel below installed version -> rolled back, not upgrade.
    assert!(!is_catalog_upgrade_available(&item, Some("1.3.0")));
    assert!(is_catalog_channel_rolled_back(&item, Some("1.3.0")));
    // Not installed yet -> no upgrade badge.
    assert!(!is_catalog_upgrade_available(&item, None));

    // Metadata resolvers.
    assert_eq!(
        catalog_item_release_notes(&item),
        Some("Added bell audio and dark mode")
    );
    assert_eq!(
        catalog_item_repository_url(&item),
        Some("https://github.com/fabushi/zen-timer")
    );
    assert_eq!(
        catalog_item_forked_from(&item).map(|f| f.app_id.as_str()),
        Some("community.fabushi-studio.base-timer")
    );
    assert!(catalog_item_allows_remix(&item));

    // Beta-only channel item must NOT trigger a stable upgrade badge.
    item.active_channel = Some("beta".to_string());
    assert!(!is_catalog_upgrade_available(&item, Some("1.0.0")));

    // Listing fallback when top-level catalog fields are absent.
    let listing_only = AppCatalogItemDto {
        id: "community.fabushi-studio.fallback".to_string(),
        slug: "fallback".to_string(),
        name: "Fallback".to_string(),
        version: "1.0.0".to_string(),
        distribution_kind: AppDistributionKind::HostedUrl,
        listing: Some(AppStoreListingSpec {
            release_notes: Some("From listing".to_string()),
            repository_url: Some("https://github.com/fabushi/fallback".to_string()),
            allow_remix: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(!is_catalog_upgrade_available(&listing_only, Some("0.9.0")));
    assert_eq!(catalog_item_release_notes(&listing_only), Some("From listing"));
    assert_eq!(
        catalog_item_repository_url(&listing_only),
        Some("https://github.com/fabushi/fallback")
    );
    assert!(catalog_item_allows_remix(&listing_only));
}

#[test]
fn app_store_catalog_source_policy_and_pricing_badges() {
    use gpui_telegram_proto::miniapp_package_contracts::{
        AppCatalogItemDto, AppDistributionKind, AppMonetizationSpec, AppPricingModel,
        AppSourcePolicySpec, AppSourceVisibility,
    };

    use super::builtin_flagship_catalog_item;
    use crate::views::content_hub::app_store_view::{
        catalog_item_allows_remix, catalog_item_pricing_badge, catalog_item_source_policy_badge,
    };

    let flagship = builtin_flagship_catalog_item();
    assert!(!catalog_item_allows_remix(&flagship));
    assert_eq!(
        catalog_item_source_policy_badge(&flagship, "zh-CN"),
        Some(("闭源受保护", true))
    );
    assert_eq!(
        catalog_item_source_policy_badge(&flagship, "en-US"),
        Some(("Source Protected", true))
    );
    assert_eq!(
        catalog_item_pricing_badge(&flagship, "zh-CN"),
        Some("含内购")
    );
    assert_eq!(
        catalog_item_pricing_badge(&flagship, "en-US"),
        Some("Freemium")
    );

    // Closed source_policy MUST override allow_remix=true.
    let closed_paid = AppCatalogItemDto {
        id: "com.example.pro".to_string(),
        slug: "pro".to_string(),
        name: "Pro".to_string(),
        version: "1.0.0".to_string(),
        distribution_kind: AppDistributionKind::FappBundle,
        allow_remix: true,
        source_policy: Some(AppSourcePolicySpec {
            visibility: AppSourceVisibility::Closed,
            allow_ai_read: false,
            allow_ai_derive: false,
            require_attribution: true,
        }),
        monetization: Some(AppMonetizationSpec {
            pricing_model: AppPricingModel::OneTime,
            price_minor: Some(1999),
            currency: Some("USD".to_string()),
            require_entitlement_for_download: true,
            require_entitlement_for_launch: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(!catalog_item_allows_remix(&closed_paid));
    assert_eq!(
        catalog_item_source_policy_badge(&closed_paid, "zh-CN"),
        Some(("闭源受保护", true))
    );
    assert_eq!(
        catalog_item_pricing_badge(&closed_paid, "zh-CN"),
        Some("付费买断")
    );

    // InspectOnly + Subscription.
    let inspect_sub = AppCatalogItemDto {
        distribution_kind: AppDistributionKind::FappBundle,
        source_policy: Some(AppSourcePolicySpec {
            visibility: AppSourceVisibility::InspectOnly,
            allow_ai_read: true,
            allow_ai_derive: false,
            require_attribution: true,
        }),
        monetization: Some(AppMonetizationSpec {
            pricing_model: AppPricingModel::Subscription,
            price_minor: Some(990),
            currency: Some("CNY".to_string()),
            subscription_period_secs: Some(2_592_000),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(!catalog_item_allows_remix(&inspect_sub));
    assert_eq!(
        catalog_item_source_policy_badge(&inspect_sub, "zh-CN"),
        Some(("源码只读", false))
    );
    assert_eq!(
        catalog_item_pricing_badge(&inspect_sub, "zh-CN"),
        Some("订阅制")
    );

    // Open + Free -> no protection pill, no pricing pill, remix allowed when enabled.
    let open_free = AppCatalogItemDto {
        distribution_kind: AppDistributionKind::FappBundle,
        allow_remix: true,
        source_policy: Some(AppSourcePolicySpec {
            visibility: AppSourceVisibility::Open,
            allow_ai_read: true,
            allow_ai_derive: true,
            require_attribution: false,
        }),
        monetization: Some(AppMonetizationSpec {
            pricing_model: AppPricingModel::Free,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(catalog_item_allows_remix(&open_free));
    assert_eq!(catalog_item_source_policy_badge(&open_free, "zh-CN"), None);
    assert_eq!(catalog_item_pricing_badge(&open_free, "zh-CN"), None);
}

#[test]
fn desktop_miniapp_studio_bridge_tree_conversion_git_checkpoint_and_release_tag() {
    use base64::Engine as _;
    use fabushi_harness::apps::{
        MiniAppScaffoldRequest, MiniAppTemplateKind, list_git_checkpoints, scaffold_miniapp_project,
    };
    use gpui_telegram_proto::miniapp_repo_contracts::{MiniAppFileContentDto, MiniAppTreeResponse};

    use crate::views::app_shell::desktop_miniapp_studio_bridge::{
        record_preview_git_checkpoint, tag_published_git_release, tree_response_to_revision_tree,
    };

    // 1. Wire `MiniAppTreeResponse` -> `MiniAppRevisionTree` (UTF-8 text + base64 binary + manifest fallback).
    let bin_payload = vec![0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let tree_resp = MiniAppTreeResponse {
        app_id: "community.fabushi-studio.tree-test".to_string(),
        rev_id: "rev_1234567890".to_string(),
        tree_sha256: "b".repeat(64),
        manifest_json: Some(r#"{"schema":"fabushi.app/v1"}"#.to_string()),
        entries: Vec::new(),
        files: vec![
            MiniAppFileContentDto {
                path: "ui/web/index.html".to_string(),
                sha256: sha256_hex(b"<h1>Hi</h1>"),
                size_bytes: 11,
                is_binary: false,
                text_content: Some("<h1>Hi</h1>".to_string()),
                base64_content: None,
            },
            MiniAppFileContentDto {
                path: "assets/icon.png".to_string(),
                sha256: sha256_hex(&bin_payload),
                size_bytes: bin_payload.len() as u64,
                is_binary: true,
                text_content: None,
                base64_content: Some(base64::engine::general_purpose::STANDARD.encode(&bin_payload)),
            },
        ],
    };
    let parsed = tree_response_to_revision_tree(&tree_resp).expect("convert tree response");
    assert!(parsed.files.contains_key("manifest.json"));
    assert_eq!(parsed.files.get("ui/web/index.html").map(Vec::as_slice), Some(&b"<h1>Hi</h1>"[..]));
    assert_eq!(parsed.files.get("assets/icon.png").map(Vec::as_slice), Some(bin_payload.as_slice()));

    // Hostile `.git/config` entry inside cloud tree response MUST be rejected fail-closed.
    let hostile = MiniAppTreeResponse {
        files: vec![MiniAppFileContentDto {
            path: ".git/config".to_string(),
            sha256: sha256_hex(b"[core]"),
            size_bytes: 6,
            is_binary: false,
            text_content: Some("[core]".to_string()),
            base64_content: None,
        }],
        ..Default::default()
    };
    assert!(tree_response_to_revision_tree(&hostile).is_err());

    // 2. Local Git checkpoint on preview + release tag on store publish inside TempDir.
    let tmp = TempDir::new().expect("tempdir");
    let studio_root = tmp.path().join("miniapp-studio");
    let scaffolded = scaffold_miniapp_project(
        &studio_root,
        &MiniAppScaffoldRequest {
            slug: "checkpoint-demo".to_string(),
            name: "Checkpoint Demo".to_string(),
            description: "Local git checkpoint verification app".to_string(),
            category: "tools".to_string(),
            author_name: "Fabushi Dev".to_string(),
            template: MiniAppTemplateKind::WebCanvas,
            capabilities: vec!["storage.local".to_string()],
            allow_hosts: Vec::new(),
            app_id: None,
            icon_emoji: Some("🧭".to_string()),
            creator_bot_user_id: None,
        },
    )
    .expect("scaffold project");

    // Mutate HTML and invoke `record_preview_git_checkpoint` -> saves a new checkpoint commit.
    let index_path = scaffolded.project_dir.join("ui/web/index.html");
    fs::write(&index_path, "<!doctype html><html><body>v1.0.0 edit</body></html>")
        .expect("mutate index.html");
    let note = record_preview_git_checkpoint(&scaffolded.project_dir, "checkpoint-demo", "1.0.0");
    if let Some(msg) = note {
        assert!(msg.contains("preview: checkpoint-demo v1.0.0"));
        let tag = tag_published_git_release(
            &scaffolded.project_dir,
            "checkpoint-demo",
            "1.0.0",
            Some("First official release"),
        );
        assert_eq!(tag.as_deref(), Some("v1.0.0"));
        let cps = list_git_checkpoints(&scaffolded.project_dir, 10).expect("list checkpoints");
        assert!(cps.len() >= 2);
        assert!(cps[0].tags.iter().any(|t| t == "v1.0.0"));
    }
}

fn build_plain_tar_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(name, data) in entries {
        let mut hdr = [0u8; 512];
        let name_bytes = name.as_bytes();
        hdr[..name_bytes.len()].copy_from_slice(name_bytes);
        hdr[100..108].copy_from_slice(b"0000644\0");
        hdr[108..116].copy_from_slice(b"0000000\0");
        hdr[116..124].copy_from_slice(b"0000000\0");
        let size_oct = format!("{:011o}\0", data.len());
        hdr[124..136].copy_from_slice(size_oct.as_bytes());
        hdr[136..148].copy_from_slice(b"14700000000\0");
        hdr[148..156].copy_from_slice(b"        ");
        hdr[156] = b'0';
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let cksum: u32 = hdr.iter().map(|&b| b as u32).sum();
        let cksum_str = format!("{cksum:06o}\0 ");
        hdr[148..156].copy_from_slice(cksum_str.as_bytes());
        out.extend_from_slice(&hdr);
        out.extend_from_slice(data);
        let rem = data.len() % 512;
        if rem != 0 {
            out.resize(out.len() + (512 - rem), 0);
        }
    }
    out.resize(out.len() + 1024, 0);
    out
}

#[test]
fn desktop_fapp_host_inspects_and_installs_plain_codex_and_static_web_archives() {
    use super::DesktopStandardPluginInstallResult;
    use fabushi_harness::apps::{PluginArchiveFormat, PluginPackageKind};

    let tmp = TempDir::new().expect("tempdir");
    let host = DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open");

    // 1. Plain Codex-style plugin archive (wrapper dir + plugin.json + SKILL.md + mcp.json)
    let codex_tar = build_plain_tar_bytes(&[
        (
            "codex-demo/.codex-plugin/plugin.json",
            br#"{
              "name": "codex-demo",
              "version": "1.1.0",
              "description": "Portable Codex plugin archive",
              "interface": { "displayName": "Codex Demo" }
            }"#,
        ),
        (
            "codex-demo/skills/helper/SKILL.md",
            b"---\nname: helper\ndescription: Helpful skill\n---\n\n# Helper\nDo useful things.\n",
        ),
        (
            "codex-demo/mcp.json",
            br#"{
              "mcpServers": {
                "notes": { "url": "https://notes.example.com/mcp" }
              }
            }"#,
        ),
    ]);

    let (_norm, preview) = host
        .inspect_standard_plugin_archive(&codex_tar, Some("codex-demo.tar"))
        .expect("inspect plain codex tar");
    assert_eq!(preview.source_format, PluginArchiveFormat::Tar);
    assert_eq!(preview.package_kind, PluginPackageKind::AgentPlugin);
    assert_eq!(preview.skills.len(), 1);
    assert_eq!(preview.mcp_servers.len(), 1);
    assert!(preview.security_scan.passed);

    let res = host
        .install_standard_plugin_archive_with_gate(&codex_tar, Some("codex-demo.tar"), true)
        .expect("install plain codex tar");
    match res {
        DesktopStandardPluginInstallResult::Installed { outcome, normalized } => {
            assert_eq!(outcome.record.name, "Codex Demo");
            assert_eq!(normalized.discovered_skills.len(), 1);
            assert_eq!(normalized.discovered_mcp_servers.len(), 1);
        }
        other => panic!("expected Installed, got {other:?}"),
    }

    // 2. Plain static HTML bundle (no manifest.json at all)
    let web_tar = build_plain_tar_bytes(&[(
        "quick-tool/index.html",
        b"<!doctype html><html><head><title>Quick Tool</title></head><body><h1>Hi</h1></body></html>",
    )]);
    let res_web = host
        .install_standard_plugin_archive_with_gate(&web_tar, Some("quick-tool.tar"), false)
        .expect("install plain static web tar");
    match res_web {
        DesktopStandardPluginInstallResult::Installed { outcome, normalized } => {
            assert_eq!(normalized.package_kind, PluginPackageKind::StaticWebApp);
            assert_eq!(outcome.record.name, "Quick Tool");
            assert_eq!(
                outcome.record.manifest.entry.web_index.as_deref(),
                Some("index.html")
            );
            let html = host
                .resolve_verified_asset(&outcome.record.app_id, "index.html")
                .expect("serve synthesized index.html offline");
            assert!(String::from_utf8_lossy(&html.bytes).contains("Quick Tool"));
        }
        other => panic!("expected Installed, got {other:?}"),
    }
    assert_eq!(host.list_installed().len(), 2);
}

#[test]
fn interactive_fapp_routes_sidepanel_webview_to_loopback_runtime_with_three_vendor() {
    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(
        DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open"),
    );
    host.ensure_flagship_installed().expect("install flagship");

    // 1. Standard non-interactive `.fapp` stays on strict `fabushi-app://` without starting loopback.
    let mut flagship_wv = BotAttachWebView::new();
    let flagship_spec = flagship_wv
        .load_fapp_offline(Arc::clone(&host), "com.fabushi.global-dharma")
        .expect("launch flagship");
    assert!(flagship_spec.interactive_loopback_url.is_none());
    assert!(flagship_wv.fapp_loopback_url.is_none());
    assert_eq!(flagship_wv.resolved_webview_url(), flagship_spec.entry_uri);

    // 2. Interactive Three.js/WebGL `.fapp` routes WebView URL to `LocalSceneRuntimeServer`
    //    while keeping `entry_uri` & `wv.url` as canonical `fabushi-app://...`.
    let html = r#"<!doctype html>
<html>
<head>
<script type="importmap">
{ "imports": { "three": "/vendor/three@0.180.0/three.module.js" } }
</script>
</head>
<body>
<div id="boot">Waking the engine…</div>
<canvas id="view"></canvas>
<script id="ph-shared">window.__PRISMHOLD_SHARED__ = true;</script>
<script type="module">
import * as THREE from 'three';
window.__PRISMHOLD_THREE__ = THREE;
</script>
</body>
</html>"#;
    let built = fabushi_harness::apps::build_interactive_fapp_package(
        &fabushi_harness::apps::InteractivePackageInput {
            app_id: "io.fabushi.showcase.prismhold-sidepanel-test".to_string(),
            slug: "prismhold-sidepanel-test".to_string(),
            name: "Prismhold Test".to_string(),
            description: "3D WebGL interactive game".to_string(),
            trust_tier: AppTrustTier::Community,
            html_content: html.to_string(),
            signing: Some(fabushi_harness::apps::InteractiveSigningConfig {
                signing_key_hex: None,
                key_id: "showcase-test".to_string(),
            }),
            ..fabushi_harness::apps::InteractivePackageInput::default()
        },
    )
    .expect("build interactive fapp");
    match host
        .install_package_with_gate(&built.fapp_bytes, false)
        .expect("install interactive fapp")
    {
        DesktopFappInstallResult::Installed(_) => {}
        other => panic!("expected Installed, got {other:?}"),
    }

    let mut wv = BotAttachWebView::new();
    let spec = wv
        .load_fapp_offline(
            Arc::clone(&host),
            "io.fabushi.showcase.prismhold-sidepanel-test",
        )
        .expect("launch interactive fapp in side panel webview");
    assert_eq!(
        spec.entry_uri,
        "fabushi-app://io.fabushi.showcase.prismhold-sidepanel-test/ui/web/index.html"
    );
    let loopback = spec
        .interactive_loopback_url
        .clone()
        .expect("interactive .fapp must receive loopback runtime URL");
    assert!(loopback.starts_with("http://127.0.0.1:"));
    assert!(loopback.contains("/fapp/io.fabushi.showcase.prismhold-sidepanel-test/"));
    assert!(loopback.contains("mode=explore"));
    assert!(loopback.contains("autoplay=0"));
    assert!(loopback.contains("dpr=auto"));
    assert!(wv.fapp_offline_mode);
    assert!(wv.is_fapp_offline_uri());
    assert_eq!(wv.resolved_webview_url(), loopback);
    assert!(!wv.resolved_webview_url().contains("tgWebAppData="));

    // Direct `fabushi-app://` resolution also serves bundled Three.js r180 vendor modules.
    let direct_vendor = host
        .resolve_fabushi_app_uri(
            "fabushi-app://io.fabushi.showcase.prismhold-sidepanel-test/vendor/three@0.180.0/three.module.js",
        )
        .expect("direct fabushi-app vendor resolution");
    assert!(String::from_utf8_lossy(&direct_vendor.bytes).contains("WebGLRenderer"));

    // Live loopback HTTP GET serves rewritten HTML with loopback CSP + offline Three.js module.
    let (csp_hdr, html_body, vendor_body) = super::run_fapp_async(async move {
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("loopback reqwest client");
        let resp = client
            .get(&loopback)
            .send()
            .await
            .expect("GET loopback interactive fapp");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let csp = resp
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let body = resp.text().await.expect("html text");

        let token_prefix = loopback
            .split("/fapp/")
            .next()
            .expect("loopback token prefix");
        let vendor_url = format!("{token_prefix}/vendor/three@0.180.0/three.module.js");
        let v_resp = client
            .get(&vendor_url)
            .send()
            .await
            .expect("GET loopback three vendor");
        assert_eq!(v_resp.status(), reqwest::StatusCode::OK);
        let v_body = v_resp.text().await.expect("vendor text");
        (csp, body, v_body)
    });
    assert!(csp_hdr.contains("'unsafe-inline'"));
    assert!(csp_hdr.contains("blob:"));
    assert!(html_body.contains("/vendor/three@0.180.0/three.module.js"));
    assert!(html_body.contains("window.__PRISMHOLD_SHARED__"));
    assert!(vendor_body.contains("WebGLRenderer"));
}
