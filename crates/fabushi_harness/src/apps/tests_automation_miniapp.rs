//! Unit tests for auto-generated Automation Plugin Mini-App UI, Companion Bot metadata
//! packaging, `FabushiWorkflowService::with_apps_root` / `owner_bot_id` persistence,
//! and companion-bot seeding during plugin automation lifecycle sync.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::json;
use tempfile::tempdir;

use super::archive_automations::PluginAutomationSpec;
use super::archive_normalize::normalize_plugin_archive_for_local_install;
use super::automation_lifecycle::{
    PluginAutomationSyncOptions, sync_installed_plugin_automations,
};
use super::automation_miniapp_ui::synthesize_automation_miniapp_html;
use super::automation_packager::{
    AutomationPluginPackageRequest, PackageWorkflowPluginOptions, package_automation_plugin,
    package_workflow_record_as_plugin, package_workflow_record_as_plugin_with_options,
};
use super::installer::{FabushiAppInstaller, InstallOptions};
use super::manifest::AppTrustTier;
use super::package::{FappVerificationPolicy, generate_ed25519_keypair};
use super::preflight::run_preflight_fapp;
use crate::scheduler::{MisfirePolicy, ScheduleSpec};
use crate::storage::FabushiStateDb;
use crate::workflows::{
    CreateWorkflowInput, DurableWorkflow, FabushiWorkflowService, UpdateWorkflowInput,
    WorkflowExecutionMode, WorkflowRecord,
};

fn sample_script_workflow(id: &str, name: &str, desc: &str) -> DurableWorkflow {
    let mut wf = DurableWorkflow::inline_script(
        id,
        name,
        "schedule",
        "python3",
        "#!/usr/bin/env python3\n# /// script\n# requires-python = \">=3.11\"\n# ///\nimport json, os\nwith open(os.environ['FABUSHI_OUTPUT'], 'w') as f:\n    json.dump({'status': 'ok', 'summary': 'done'}, f)\n",
        Vec::new(),
        BTreeMap::new(),
        Some(30),
    );
    wf.description = desc.to_string();
    wf
}

fn sample_workflow_record(id: &str, name: &str, desc: &str) -> WorkflowRecord {
    WorkflowRecord {
        workflow_id: id.to_string(),
        name: name.to_string(),
        description: desc.to_string(),
        owner_bot_id: Some("600777".to_string()),
        owner_user_id: Some("1001".to_string()),
        target_chat_id: Some(4242),
        deliver_to_chat: true,
        mode: WorkflowExecutionMode::ZeroTokenScript,
        workflow: sample_script_workflow(id, name, desc),
        schedule: Some(ScheduleSpec::Cron {
            expression: "0 8 * * *".to_string(),
            timezone: Some("Asia/Shanghai".to_string()),
        }),
        misfire_policy: MisfirePolicy::default(),
        enabled: true,
        version: 1,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
        last_run_id: None,
        last_run_status: None,
        last_run_at_ms: None,
        source_plugin_app_id: None,
        source_plugin_automation_id: None,
        has_plugin_ui: false,
    }
}

#[test]
fn package_workflow_record_as_plugin_with_options_generates_verified_miniapp_ui_and_companion_bot() {
    let record = sample_workflow_record(
        "daily_brief_sync",
        "Daily Brief Sync",
        "Collects daily metrics at zero tokens and posts a concise digest.",
    );
    let (signing_key, verifying_key) = generate_ed25519_keypair().expect("ed25519 keypair");

    let packaged = package_workflow_record_as_plugin_with_options(
        &record,
        PackageWorkflowPluginOptions {
            skill_markdown: Some(
                "---\nname: daily-brief-sync\ndescription: Daily zero-token digest\n---\n# Daily Brief Sync\n"
                    .to_string(),
            ),
            ui_web_files: BTreeMap::new(),
            ui_schema: None,
            companion_bot_user_id: Some(600_777),
            companion_bot_username: Some("@daily_brief_bot".to_string()),
            auto_generate_miniapp_ui: true,
        },
        Some(&signing_key),
    )
    .expect("package with auto-generated miniapp UI and companion bot");

    assert!(packaged.has_ui);
    assert!(packaged.requires_desktop);
    assert_eq!(packaged.manifest.entry.web_dir.as_deref(), Some("ui/web"));
    assert_eq!(
        packaged.manifest.entry.web_index.as_deref(),
        Some("ui/web/index.html")
    );
    assert_eq!(packaged.manifest.author.creator_bot_user_id, Some(600_777));
    let compat = packaged
        .manifest
        .compat
        .as_ref()
        .expect("manifest.compat should be populated");
    assert_eq!(compat.bot_username.as_deref(), Some("daily_brief_bot"));
    assert_eq!(compat.short_name.as_deref(), Some(packaged.manifest.slug.as_str()));
    assert_eq!(compat.peer_types, vec!["private".to_string()]);
    assert!(
        packaged
            .manifest
            .capabilities
            .required
            .iter()
            .any(|c| c == "storage.local")
    );
    assert!(
        packaged
            .manifest
            .capabilities
            .optional
            .iter()
            .any(|c| c == "workflow.trigger")
    );

    let key_id = super::reviewer::key_id_for_verifying_key(&verifying_key);
    let policy = FappVerificationPolicy::default()
        .allow_local_dev(true)
        .with_trusted_key(key_id, verifying_key);

    let normalized = normalize_plugin_archive_for_local_install(
        &packaged.zip_bytes,
        Some("daily-brief-sync.zip"),
        &policy,
    )
    .expect("archive_normalize must succeed cleanly");
    assert!(normalized.has_plugin_ui());
    let index_bytes = normalized
        .verified
        .files
        .get("ui/web/index.html")
        .expect("synthesized ui/web/index.html must exist");
    let html = std::str::from_utf8(index_bytes).expect("valid utf8 html");
    assert!(html.contains("fabushi.host.v1"));
    assert!(html.contains("workflow.trigger"));
    assert!(html.contains("@daily_brief_bot"));
    assert!(html.contains("0-Token"));
    assert!(html.contains("一键运行 / Run"));
    assert!(html.contains("试跑 / Dry-Run"));

    let preflight = run_preflight_fapp(&packaged.zip_bytes, &policy).expect("preflight");
    assert!(
        preflight.report.passed,
        "preflight blockers: {:?}",
        preflight.report.blockers
    );
    assert!(
        preflight.report.blockers.is_empty(),
        "expected zero blockers: {:?}",
        preflight.report.blockers
    );
    assert!(
        preflight.report.warnings.is_empty(),
        "expected zero warnings: {:?}",
        preflight.report.warnings
    );

    // Backwards compatibility: legacy 5-arg packager defaults to headless when no UI is passed.
    let legacy = package_workflow_record_as_plugin(&record, None, None, None, None)
        .expect("legacy packager stays headless by default");
    assert!(!legacy.has_ui);
    assert!(legacy.manifest.entry.web_index.is_none());
}

#[test]
fn synthesize_automation_miniapp_html_escapes_xss_and_bidi_in_metadata() {
    let spec_a = PluginAutomationSpec {
        id: "job_alpha".to_string(),
        name: "Alpha <img src=x onerror=alert(1)>".to_string(),
        description: "Primary task".to_string(),
        mode: WorkflowExecutionMode::ZeroTokenScript,
        schedule: Some(ScheduleSpec::Cron {
            expression: "*/15 * * * *".to_string(),
            timezone: Some("UTC".to_string()),
        }),
        misfire_policy: MisfirePolicy::default(),
        enabled: true,
        deliver_to_chat: false,
        script_path: Some("scripts/alpha.py".to_string()),
        interpreter: Some("python3".to_string()),
        args: Vec::new(),
        env: BTreeMap::new(),
        timeout_secs: Some(30),
        wasm_scheduled: false,
        default_params: json!({
            "query": "</script><script>alert('xss')</script>",
            "limit": 25
        }),
        required_secrets: Vec::new(),
        workflow: None,
    };
    let spec_b = PluginAutomationSpec {
        id: "job_beta".to_string(),
        name: "Beta Task".to_string(),
        description: "Secondary task".to_string(),
        ..spec_a.clone()
    };

    let bytes = synthesize_automation_miniapp_html(
        "<script>alert('name')</script> & \"Quotes\"",
        "<img src=x onerror=alert(1)> \u{202E}bidi-desc",
        "1.0.0\"<bad>",
        "community.automation.xss-safe",
        Some("@evil\"<script>alert(2)</script>"),
        &[spec_a, spec_b],
    );
    let html = String::from_utf8(bytes).expect("valid utf-8 HTML");

    assert!(!html.contains("<script>alert("));
    assert!(!html.contains("<img src=x"));
    assert!(!html.contains("</script><script>"));
    assert!(!html.contains('\u{202E}'));
    assert!(!html.contains("http://"));
    assert!(!html.contains("https://"));
    assert!(!html.contains("javascript:"));
    assert!(!html.contains("eval("));
    assert!(!html.contains("document.write("));

    assert!(html.contains("&lt;script&gt;alert(&#39;name&#39;)&lt;/script&gt; &amp; &quot;Quotes&quot;"));
    assert!(html.contains("&lt;img src=x onerror=alert(1)&gt;"));
    assert!(html.contains("\\u003c/script\\u003e\\u003cscript\\u003e"));
    assert!(html.contains("id=\"selectorWrap\" class=\"field-group\""));
    assert!(html.contains("workflow.trigger"));

    // Verify a packaged plugin with adversarial HTML characters still passes Stage-1 preflight.
    let mut req = AutomationPluginPackageRequest::from_script(
        "xss_safe_check",
        "Safe <Plugin> & \"Check\"",
        "Validates escaped HTML & JSON in Mini-App UI cleanly.",
        "scripts/run.sh",
        "#!/bin/sh\nprintf '{\"status\":\"ok\"}' > \"$FABUSHI_OUTPUT\"\n",
        None,
    );
    req.trust_tier = AppTrustTier::LocalDev;
    req.companion_bot_username = Some("@safe_bot".to_string());
    req.auto_generate_miniapp_ui = true;
    let pkg = package_automation_plugin(req, None).expect("package escaped plugin");
    let policy = FappVerificationPolicy::default().allow_local_dev(true);
    let preflight = run_preflight_fapp(&pkg.zip_bytes, &policy).expect("preflight");
    assert!(preflight.report.passed, "{:?}", preflight.report.blockers);
    assert!(preflight.report.blockers.is_empty());
}

#[test]
fn workflow_service_with_apps_root_and_owner_bot_id_sqlite_persistence() {
    let dir = tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).expect("open db"));
    let workflows_root = dir.path().join("acct_a").join("workflows");
    let explicit_apps = dir.path().join("shared_global_apps");

    let default_svc = FabushiWorkflowService::new(Arc::clone(&db), &workflows_root);
    assert_eq!(default_svc.apps_root(), dir.path().join("acct_a").join("apps"));

    let svc = FabushiWorkflowService::new(Arc::clone(&db), &workflows_root)
        .with_apps_root(&explicit_apps);
    assert_eq!(svc.apps_root(), explicit_apps);

    let wf = sample_script_workflow(
        "wf_owner_bot_test",
        "Owner Bot Persistence Test",
        "Tests durable SQLite owner_bot_id updates.",
    );
    let created = svc
        .create_workflow(CreateWorkflowInput {
            owner_bot_id: None,
            owner_user_id: Some("42".to_string()),
            target_chat_id: None,
            deliver_to_chat: false,
            mode: WorkflowExecutionMode::ZeroTokenScript,
            workflow: wf,
            schedule: None,
            misfire_policy: MisfirePolicy::default(),
            enabled: true,
            source_plugin_app_id: None,
            source_plugin_automation_id: None,
            has_plugin_ui: false,
        })
        .expect("create workflow");
    assert_eq!(created.owner_bot_id, None);

    // Mount companion bot and verify SQLite round-trip.
    let mounted = svc
        .update_workflow(
            "wf_owner_bot_test",
            UpdateWorkflowInput {
                owner_bot_id: Some(Some("  bot_alpha  ".to_string())),
                ..Default::default()
            },
        )
        .expect("mount companion bot");
    assert_eq!(mounted.owner_bot_id.as_deref(), Some("bot_alpha"));
    let reloaded = svc
        .get_workflow("wf_owner_bot_test")
        .expect("get")
        .expect("present");
    assert_eq!(reloaded.owner_bot_id.as_deref(), Some("bot_alpha"));

    // Updating another field with owner_bot_id: None preserves existing owner_bot_id.
    let renamed = svc
        .update_workflow(
            "wf_owner_bot_test",
            UpdateWorkflowInput {
                name: Some("Owner Bot Renamed".to_string()),
                owner_bot_id: None,
                ..Default::default()
            },
        )
        .expect("rename");
    assert_eq!(renamed.owner_bot_id.as_deref(), Some("bot_alpha"));

    // Explicit clear with Some(None) persists NULL in SQLite.
    let cleared = svc
        .update_workflow(
            "wf_owner_bot_test",
            UpdateWorkflowInput {
                owner_bot_id: Some(None),
                ..Default::default()
            },
        )
        .expect("clear companion bot");
    assert_eq!(cleared.owner_bot_id, None);
    let reloaded_cleared = svc
        .get_workflow("wf_owner_bot_test")
        .expect("get")
        .expect("present");
    assert_eq!(reloaded_cleared.owner_bot_id, None);

    // Whitespace-only string normalizes to None cleanly.
    let blank = svc
        .update_workflow(
            "wf_owner_bot_test",
            UpdateWorkflowInput {
                owner_bot_id: Some(Some("   ".to_string())),
                ..Default::default()
            },
        )
        .expect("blank bot id");
    assert_eq!(blank.owner_bot_id, None);
}

#[test]
fn sync_installed_plugin_automations_seeds_and_preserves_companion_bot() {
    let dir = tempdir().expect("tempdir");
    let apps_root = dir.path().join("apps");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).expect("db"));
    let svc = FabushiWorkflowService::new(Arc::clone(&db), dir.path().join("workflows"))
        .with_apps_root(&apps_root);
    let installer = FabushiAppInstaller::open(&apps_root).expect("installer");
    let policy = FappVerificationPolicy::default().allow_local_dev(true);

    // 1. Plugin with numeric creator_bot_user_id + compat.bot_username seeds numeric bot ID.
    let record = sample_workflow_record(
        "sync_bot_numeric",
        "Numeric Companion Plugin",
        "Verifies numeric creator_bot_user_id seeding during plugin sync.",
    );
    let pkg_num = package_workflow_record_as_plugin_with_options(
        &record,
        PackageWorkflowPluginOptions {
            companion_bot_user_id: Some(700_123),
            companion_bot_username: Some("@companion_alpha".to_string()),
            auto_generate_miniapp_ui: true,
            ..Default::default()
        },
        None,
    )
    .expect("package numeric companion plugin");
    let (outcome_num, _) = installer
        .install_standard_archive(
            &pkg_num.zip_bytes,
            Some("numeric.zip"),
            &policy,
            &InstallOptions::default(),
        )
        .expect("install numeric plugin");
    let sync_num = sync_installed_plugin_automations(
        &installer,
        &svc,
        &outcome_num.record.app_id,
        &PluginAutomationSyncOptions::default(),
    )
    .expect("sync numeric plugin");
    assert_eq!(sync_num.registered_workflow_ids.len(), 1);
    let wf_num_id = &sync_num.registered_workflow_ids[0];
    let wf_num = svc
        .get_workflow(wf_num_id)
        .expect("get")
        .expect("synced workflow exists");
    assert_eq!(wf_num.owner_bot_id.as_deref(), Some("700123"));
    assert!(wf_num.has_plugin_ui);

    // User override on owner_bot_id MUST survive subsequent plugin re-syncs!
    svc.update_workflow(
        wf_num_id,
        UpdateWorkflowInput {
            owner_bot_id: Some(Some("user_override_bot".to_string())),
            ..Default::default()
        },
    )
    .expect("user override owner_bot_id");
    let resync = sync_installed_plugin_automations(
        &installer,
        &svc,
        &outcome_num.record.app_id,
        &PluginAutomationSyncOptions::default(),
    )
    .expect("re-sync");
    assert_eq!(resync.updated_workflow_ids, vec![wf_num_id.clone()]);
    let wf_after = svc.get_workflow(wf_num_id).expect("get").expect("exists");
    assert_eq!(wf_after.owner_bot_id.as_deref(), Some("user_override_bot"));

    // 2. Plugin with compat.bot_username only (no numeric creator_bot_user_id) seeds username.
    let record_u = sample_workflow_record(
        "sync_bot_username",
        "Username Companion Plugin",
        "Verifies compat.bot_username seeding when creator_bot_user_id is absent.",
    );
    let pkg_u = package_workflow_record_as_plugin_with_options(
        &record_u,
        PackageWorkflowPluginOptions {
            companion_bot_user_id: None,
            companion_bot_username: Some("@digest_helper_bot".to_string()),
            auto_generate_miniapp_ui: true,
            ..Default::default()
        },
        None,
    )
    .expect("package username companion plugin");
    let (outcome_u, _) = installer
        .install_standard_archive(
            &pkg_u.zip_bytes,
            Some("username.zip"),
            &policy,
            &InstallOptions::default(),
        )
        .expect("install username plugin");
    let sync_u = sync_installed_plugin_automations(
        &installer,
        &svc,
        &outcome_u.record.app_id,
        &PluginAutomationSyncOptions::default(),
    )
    .expect("sync username plugin");
    let wf_u = svc
        .get_workflow(&sync_u.registered_workflow_ids[0])
        .expect("get")
        .expect("synced username workflow");
    assert_eq!(wf_u.owner_bot_id.as_deref(), Some("digest_helper_bot"));
}

#[test]
fn installer_disable_and_reenable_plugin_roundtrip() {
    let dir = tempfile::tempdir().expect("tempdir");
    let installer = FabushiAppInstaller::open(dir.path().join("apps")).expect("installer");
    let policy = FappVerificationPolicy::default().allow_local_dev(true);

    let record = sample_workflow_record(
        "toggle_plugin_demo",
        "Toggle Demo Plugin",
        "Verifies disable_app and reenable_app toggle persistence.",
    );
    let pkg = package_workflow_record_as_plugin_with_options(
        &record,
        PackageWorkflowPluginOptions {
            auto_generate_miniapp_ui: true,
            ..Default::default()
        },
        None,
    )
    .expect("package");
    let (outcome, _) = installer
        .install_standard_archive(
            &pkg.zip_bytes,
            Some("toggle.zip"),
            &policy,
            &InstallOptions::default(),
        )
        .expect("install");
    let app_id = outcome.record.app_id.clone();
    assert_eq!(
        installer.get_installed(&app_id).expect("installed").status,
        super::installer::InstalledAppStatus::Active
    );

    let disabled = installer.disable_app(&app_id).expect("disable_app");
    assert_eq!(
        disabled.status,
        super::installer::InstalledAppStatus::Disabled
    );
    assert_eq!(
        installer.get_installed(&app_id).expect("reloaded").status,
        super::installer::InstalledAppStatus::Disabled
    );

    let reenabled = installer.reenable_app(&app_id).expect("reenable_app");
    assert_eq!(
        reenabled.status,
        super::installer::InstalledAppStatus::Active
    );
    assert_eq!(
        installer.get_installed(&app_id).expect("reloaded").status,
        super::installer::InstalledAppStatus::Active
    );
}

