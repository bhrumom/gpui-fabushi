//! M5 Desktop unification integration tests:
//! - Single local `FabushiLocalHarness` path normalization (`~/.fabushi/` primary + legacy fallback)
//! - Unified `FABUSHI_*` environment resolution & component lifecycle persistence in `FabushiStateDb`
//! - `ApprovalLedger` single-use consumption & anti-generalization enforcement
//! - Desktop UI entry convergence (`FABUSHI_PAGE_RAIL_WIDTH`, `NavDestination`, `BrowserEngineKind`)
//! - Brand sanitization (`strip_legacy_gateway_brand`) & `.fabushi-workflow.json` / `.openbot-workflow.json` import compatibility

use std::collections::HashMap;
use std::fs;

use fabushi_harness::brand::{BrandConfigPaths, PathSource};
use fabushi_harness::security::approval::{ApprovalCheckResult, ApprovalPolicyError};
use gpui_telegram_desktop::components::openbot_model_picker::friendly_provider_name;
use gpui_telegram_desktop::views::app_shell::{
    is_supported_workflow_export_format, is_supported_workflow_filename,
    strip_legacy_gateway_brand, FabushiLocalHarness, FABUSHI_STATE_DB_FILE,
    FABUSHI_WORKFLOW_EXPORT_FORMAT, FABUSHI_WORKFLOW_FILE_EXTENSION,
    LEGACY_WORKFLOW_EXPORT_FORMAT, LEGACY_WORKFLOW_FILE_EXTENSION,
};
use gpui_telegram_desktop::views::apple_sidebar::{
    AppleSidebarSection, DEFAULT_PINNED_SECTIONS, FABUSHI_PAGE_RAIL_WIDTH,
    OPENBOT_PAGE_RAIL_WIDTH,
};
use gpui_telegram_desktop::views::browser::BrowserEngineKind;
use gpui_telegram_desktop::views::nav_rail::NavDestination;
use gpui_telegram_desktop::views::openbot::WorkflowCanvasState;
use serde_json::json;
use tempfile::TempDir;

#[test]
fn m5_fabushi_local_harness_unifies_brand_paths_env_state_and_approvals() {
    let temp = TempDir::new().expect("tempdir");
    let home = temp.path();
    let app_root = home.join("desktop_app");
    let account_dir = app_root.join("accounts").join("srv_u77");
    fs::create_dir_all(&account_dir).expect("mkdir account_dir");

    let harness = FabushiLocalHarness::open_for_shell_with_brand_paths(
        BrandConfigPaths::for_home(home),
        &app_root,
        &account_dir,
        Some("srv_u77".to_string()),
    )
    .expect("open FabushiLocalHarness");

    assert_eq!(harness.brand_name(), "Fabushi");
    assert_eq!(harness.brand_slug(), "fabushi");
    assert_eq!(
        harness.state_db().path(),
        account_dir.join(FABUSHI_STATE_DB_FILE).as_path()
    );
    assert_eq!(
        harness.keyring_policy().primary_service(),
        "com.fabushi.harness.desktop"
    );

    // 1. Legacy read-only fallback ~/.hermes -> primary ~/.fabushi precedence.
    let legacy_dir = home.join(".hermes");
    fs::create_dir_all(&legacy_dir).expect("mkdir .hermes");
    fs::write(legacy_dir.join("settings.toml"), "source=hermes").expect("write legacy");
    let legacy_hit = harness
        .resolve_brand_config_file("settings.toml")
        .expect("fallback hit");
    assert!(legacy_hit.is_legacy());
    assert_eq!(legacy_hit.source, PathSource::Legacy(".hermes".to_string()));

    let write_dest = harness.canonical_brand_write_path("settings.toml");
    assert_eq!(write_dest, home.join(".fabushi").join("settings.toml"));
    fs::create_dir_all(write_dest.parent().expect("parent")).expect("mkdir .fabushi");
    fs::write(&write_dest, "source=fabushi").expect("write primary");
    let primary_hit = harness
        .resolve_brand_config_file("settings.toml")
        .expect("primary hit");
    assert!(!primary_hit.is_legacy());
    assert_eq!(primary_hit.source, PathSource::Primary);
    assert_eq!(primary_hit.path, write_dest);

    // 2. Environment variable resolution prefers FABUSHI_* over legacy prefixes.
    let mut vars = HashMap::new();
    vars.insert("ORCA_ENDPOINT".to_string(), "http://legacy.local".to_string());
    let from_legacy = harness
        .resolve_env_with_lookup("ENDPOINT", |k| vars.get(k).cloned())
        .expect("legacy env");
    assert!(from_legacy.is_legacy);
    assert_eq!(from_legacy.key, "ORCA_ENDPOINT");

    vars.insert(
        "FABUSHI_ENDPOINT".to_string(),
        "http://fabushi.local".to_string(),
    );
    let from_primary = harness
        .resolve_env_with_lookup("ENDPOINT", |k| vars.get(k).cloned())
        .expect("primary env");
    assert!(!from_primary.is_legacy);
    assert_eq!(from_primary.key, "FABUSHI_ENDPOINT");
    assert_eq!(from_primary.value, "http://fabushi.local");

    // 3. Subsystem root coordination & durable component registration.
    let agent_dir = harness.agent_workspace_dir();
    let orca_dir = harness.orca_workspace_dir();
    let browser_dir = harness.bot_browser_dir(Some(77));
    let coding_dir = harness.coding_host_dir(77);
    assert!(agent_dir.starts_with(&account_dir));
    assert!(orca_dir.starts_with(&account_dir));
    assert!(browser_dir.starts_with(&account_dir));
    assert!(coding_dir.starts_with(&account_dir));
    assert_eq!(
        harness.shared_browser_engine_root(),
        app_root.join("global").join("browser-engine")
    );

    harness.record_runtime_component("bot_browser", &browser_dir);
    let saved = harness
        .read_runtime_component("bot_browser")
        .expect("saved component");
    assert!(saved.contains("bot_browser"));
    assert!(saved.contains("srv_u77"));

    // 4. Value-bound ApproveOnce and shell prefix denial.
    let args = json!({"path": "build/out"});
    harness.approvals().grant_once("srv_u77", "fs_delete", &args);
    assert!(matches!(
        harness
            .approvals()
            .check_and_consume("srv_u77", "fs_delete", &args, None),
        ApprovalCheckResult::ApprovedOnceConsumed { .. }
    ));
    assert!(!harness
        .approvals()
        .check_and_consume("srv_u77", "fs_delete", &args, None)
        .is_approved());
    assert!(matches!(
        harness
            .approvals()
            .grant_session_command_prefix("srv_u77", "terminal", "python3 -c 'print(1)'"),
        Err(ApprovalPolicyError::ShellPrefixGeneralizationForbidden { .. })
    ));
}

#[test]
fn m5_desktop_navigation_brand_convergence_and_layout_contracts() {
    // R5 contract preserved and Fabushi alias matches identically.
    assert_eq!(OPENBOT_PAGE_RAIL_WIDTH, 52.0);
    assert_eq!(FABUSHI_PAGE_RAIL_WIDTH, 52.0);
    assert_eq!(
        DEFAULT_PINNED_SECTIONS,
        [
            AppleSidebarSection::Workflows,
            AppleSidebarSection::Community,
            AppleSidebarSection::Music,
        ]
    );

    // Parallel entry labels unified under Fabushi semantics.
    assert_eq!(NavDestination::OrcaBots.localized_label("zh-CN"), "Fabushi 智能体");
    assert_eq!(NavDestination::OrcaBots.localized_label("en"), "Fabushi Agents");
    assert_eq!(NavDestination::OrcaIde.localized_label("zh-CN"), "Fabushi 工作台");
    assert_eq!(NavDestination::OrcaIde.localized_label("en"), "Fabushi Workspace");
    assert_eq!(
        BrowserEngineKind::CefEngine.display_name(),
        "Fabushi Browser Engine"
    );
}

#[test]
fn m5_brand_cleaning_and_workflow_format_compatibility() {
    // Legacy gateway brand suffix/prefix stripping while preserving third-party CLI names.
    assert_eq!(
        strip_legacy_gateway_brand("Magpie Google Vertex AI (Magpie)"),
        "Google Vertex AI"
    );
    assert_eq!(strip_legacy_gateway_brand("Custom Gateway (Magpie)"), "Custom Gateway");
    assert_eq!(friendly_provider_name("claude", "Claude"), "Claude");
    assert_eq!(friendly_provider_name("codex", "Codex"), "ChatGPT");
    assert_eq!(friendly_provider_name("opencode", "OpenCode"), "OpenCode");

    // Portable workflows prefer .fabushi-workflow.json and remain compatible with legacy .openbot-workflow.json.
    assert_eq!(FABUSHI_WORKFLOW_FILE_EXTENSION, "fabushi-workflow.json");
    assert_eq!(LEGACY_WORKFLOW_FILE_EXTENSION, "openbot-workflow.json");
    assert!(is_supported_workflow_filename("release.fabushi-workflow.json"));
    assert!(is_supported_workflow_filename("legacy.openbot-workflow.json"));
    assert!(is_supported_workflow_export_format(FABUSHI_WORKFLOW_EXPORT_FORMAT));
    assert!(is_supported_workflow_export_format(LEGACY_WORKFLOW_EXPORT_FORMAT));

    let canvas = WorkflowCanvasState::with_sample_pipeline();
    let legacy_exported = canvas.export_portable_json();

    // Legacy "openbot.workflow" envelope imports cleanly.
    let mut from_legacy = WorkflowCanvasState::new("Empty");
    from_legacy
        .import_portable_json(&legacy_exported)
        .expect("import legacy workflow envelope");
    assert_eq!(from_legacy.graph.nodes.len(), canvas.graph.nodes.len());

    // Canonical "fabushi.workflow" envelope also imports cleanly.
    let mut fabushi_exported = legacy_exported;
    fabushi_exported["format"] = json!(FABUSHI_WORKFLOW_EXPORT_FORMAT);
    let mut from_fabushi = WorkflowCanvasState::new("Empty");
    from_fabushi
        .import_portable_json(&fabushi_exported)
        .expect("import fabushi workflow envelope");
    assert_eq!(from_fabushi.graph.nodes.len(), canvas.graph.nodes.len());
}
