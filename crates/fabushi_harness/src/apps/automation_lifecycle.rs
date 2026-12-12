//! Plugin <-> Scheduler automation lifecycle synchronization and Headless WASM
//! `WorkflowWasmBackend` adapter (`fabushi_harness::apps::automation_lifecycle`).
//!
//! Bridges installed `.zip`/`.tar.gz`/`.fapp` plugin slots (`FabushiAppInstaller`) and
//! `HostBridgeDispatcher` (zero-JIT `wasmi`) with `FabushiWorkflowService` + `FabushiScheduler`:
//! - Installing or enabling a plugin verifies its active slot assets via constant-time SHA-256
//!   and registers/updates its declared automations in `FabushiWorkflowService` with
//!   `source_plugin_app_id` ownership metadata.
//! - Disabling or quarantining a plugin disables all its scheduled workflows immediately.
//! - Uninstalling a plugin deletes all its owned workflows, scheduler jobs, and managed scripts.
//! - `HostBridgeWorkflowWasmBackend` executes `RunOp::WasmAutomation` steps cross-platform via
//!   `HeadlessWasmOp::ScheduledRun` with full `0` (Completed) / `10` (Skipped) / `20` (NeedsHuman)
//!   protocol parity.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::archive_automations::{
    AUTOMATIONS_MANIFEST_PATH, PluginAutomationAsset, check_platform_compatibility_for_automations,
    discover_plugin_automations, discover_plugin_scripts, infer_script_interpreter,
    is_bundled_script_path,
};
use super::archive_ingest::sanitize_slug;
use super::archive_normalize::NormalizedPluginPackage;
use super::installer::{
    FabushiAppInstaller, InstallOptions, InstallOutcome, InstalledAppRecord, InstalledAppStatus,
};
use super::package::FappVerificationPolicy;
use super::runtime::HostBridgeDispatcher;
use super::wasm_headless::HeadlessWasmOutcome;
use crate::workflows::wasm_bridge::{
    WasmAutomationOutcome, WasmAutomationRequest, WorkflowWasmBackend,
};
use crate::workflows::{
    CreateWorkflowInput, DurableWorkflow, FabushiWorkflowService, TakeoverRequest,
    UpdateWorkflowInput, WorkflowExecutionMode,
};

/// Options applied when registering or syncing a plugin's declared automations into
/// [`FabushiWorkflowService`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginAutomationSyncOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chat_id: Option<i64>,
    /// Optional host override for chat delivery; when `None`, uses each automation spec's `deliver_to_chat`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_deliver_to_chat: Option<bool>,
}

/// Summary returned by [`sync_installed_plugin_automations`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginAutomationSyncReport {
    pub app_id: String,
    #[serde(default)]
    pub registered_workflow_ids: Vec<String>,
    #[serde(default)]
    pub updated_workflow_ids: Vec<String>,
    #[serde(default)]
    pub disabled_workflow_ids: Vec<String>,
    #[serde(default)]
    pub removed_workflow_ids: Vec<String>,
}

/// Computes the deterministic, `validate_managed_segment`-safe workflow ID for an automation
/// owned by an installed plugin (`plugin.<slug>.<automation_id>`, <= 128 chars).
pub fn plugin_scoped_workflow_id(app_slug: &str, automation_id: &str) -> String {
    let clean_slug = sanitize_slug(app_slug, "plugin");
    let clean_auto = sanitize_slug(automation_id, "automation");
    let combined = format!("plugin.{clean_slug}.{clean_auto}");
    if combined.len() <= 128 {
        combined
    } else {
        combined.chars().take(128).collect()
    }
}

/// Loads and constant-time SHA-256 verifies all automation/script/WASM assets from an installed
/// plugin's active slot before converting or registering them with [`FabushiWorkflowService`].
pub fn load_verified_installed_plugin_automations(
    installer: &FabushiAppInstaller,
    app_id: &str,
) -> Result<(InstalledAppRecord, BTreeMap<String, Vec<u8>>, Vec<PluginAutomationAsset>), String> {
    let rec = installer
        .get_installed(app_id)
        .ok_or_else(|| format!("installed plugin `{app_id}` not found"))?;
    if rec.status != InstalledAppStatus::Active {
        return Err(format!(
            "installed plugin `{app_id}` is not active ({:?})",
            rec.status
        ));
    }

    let mut verified_files = BTreeMap::new();
    for rel_path in rec.file_hashes.keys() {
        let relevant = rel_path == AUTOMATIONS_MANIFEST_PATH
            || ((rel_path.starts_with("automations/") || rel_path.starts_with("workflows/"))
                && rel_path.ends_with(".json"))
            || is_bundled_script_path(rel_path)
            || rel_path.ends_with(".wasm");
        if !relevant {
            continue;
        }
        let asset = installer
            .resolve_verified_asset(app_id, rel_path)
            .map_err(|e| format!("failed verifying plugin asset `{rel_path}` for `{app_id}`: {e}"))?;
        verified_files.insert(rel_path.clone(), asset.bytes);
    }

    let scripts = discover_plugin_scripts(&verified_files)
        .map_err(|e| format!("plugin `{app_id}` script verification failed: {e}"))?;
    let automations = discover_plugin_automations(&verified_files, &rec.slug)
        .map_err(|e| format!("plugin `{app_id}` automation verification failed: {e}"))?;
    check_platform_compatibility_for_automations(&rec.manifest, &automations, &scripts)?;
    Ok((rec, verified_files, automations))
}

/// Builds a concrete executable [`DurableWorkflow`] and [`WorkflowExecutionMode`] from one
/// verified [`PluginAutomationAsset`] inside an installed plugin slot.
pub fn build_durable_workflow_for_plugin_automation(
    rec: &InstalledAppRecord,
    asset: &PluginAutomationAsset,
    verified_files: &BTreeMap<String, Vec<u8>>,
    workflow_id: &str,
) -> Result<(DurableWorkflow, WorkflowExecutionMode), String> {
    let trigger_src = if asset.spec.schedule.is_some() {
        "schedule"
    } else {
        "manual"
    };

    if asset.spec.wasm_scheduled {
        let mut params = BTreeMap::new();
        if let Some(obj) = asset.spec.default_params.as_object() {
            for (k, v) in obj {
                let s = match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                params.insert(k.clone(), s);
            }
        }
        let mut wf = DurableWorkflow::wasm_automation(
            workflow_id,
            &asset.spec.name,
            trigger_src,
            &rec.app_id,
            &asset.spec.id,
            params,
        );
        if !asset.spec.description.trim().is_empty() {
            wf.description = asset.spec.description.clone();
        }
        return Ok((wf, WorkflowExecutionMode::ZeroTokenWorkflow));
    }

    if let Some(mut wf) = asset.spec.workflow.clone() {
        wf.workflow_id = workflow_id.to_string();
        if wf.name.trim().is_empty() {
            wf.name = asset.spec.name.clone();
        }
        if wf.description.trim().is_empty() && !asset.spec.description.trim().is_empty() {
            wf.description = asset.spec.description.clone();
        }
        return Ok((wf, asset.spec.mode));
    }

    if let Some(ref script_rel) = asset.spec.script_path {
        let raw = verified_files.get(script_rel).ok_or_else(|| {
            format!(
                "verified bundled script `{script_rel}` missing for automation `{}`",
                asset.spec.id
            )
        })?;
        let code = std::str::from_utf8(raw).map_err(|_| {
            format!("bundled script `{script_rel}` is not valid UTF-8")
        })?;
        let interp = asset
            .spec
            .interpreter
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| infer_script_interpreter(script_rel, code));
        let mut wf = DurableWorkflow::inline_script(
            workflow_id,
            &asset.spec.name,
            trigger_src,
            interp,
            code,
            asset.spec.args.clone(),
            asset.spec.env.clone(),
            asset.spec.timeout_secs,
        );
        if !asset.spec.description.trim().is_empty() {
            wf.description = asset.spec.description.clone();
        }
        return Ok((wf, WorkflowExecutionMode::ZeroTokenScript));
    }

    Err(format!(
        "plugin automation `{}` has no runnable scriptPath, wasmScheduled, or embedded workflow",
        asset.spec.id
    ))
}

/// Synchronizes all declared automations of `app_id` between [`FabushiAppInstaller`] and
/// [`FabushiWorkflowService`] / [`crate::scheduler::FabushiScheduler`]:
/// - Active plugin: creates new workflows, updates changed workflows, and removes stale workflows
///   from prior plugin versions.
/// - Disabled / Quarantined / SafeDisabled plugin: disables all owned workflows (unscheduling them).
/// - Uninstalled plugin: deletes all owned workflows and scheduler jobs.
pub fn sync_installed_plugin_automations(
    installer: &FabushiAppInstaller,
    workflow_service: &FabushiWorkflowService,
    app_id: &str,
    options: &PluginAutomationSyncOptions,
) -> Result<PluginAutomationSyncReport, String> {
    let mut report = PluginAutomationSyncReport {
        app_id: app_id.to_string(),
        ..PluginAutomationSyncReport::default()
    };

    let Some(rec) = installer.get_installed(app_id) else {
        report.removed_workflow_ids = remove_plugin_automations(workflow_service, app_id)?;
        return Ok(report);
    };

    if rec.status != InstalledAppStatus::Active {
        report.disabled_workflow_ids = set_plugin_automations_enabled(workflow_service, app_id, false)?;
        return Ok(report);
    }

    let (verified_rec, verified_files, automations) =
        load_verified_installed_plugin_automations(installer, app_id)?;
    let has_plugin_ui =
        verified_rec.manifest.entry.web_index.is_some() || verified_rec.manifest.entry.ui_schema.is_some();

    let existing = workflow_service
        .list_workflows_by_plugin(app_id)
        .map_err(|e| format!("failed listing existing workflows for plugin `{app_id}`: {e}"))?;
    let existing_by_id: BTreeMap<String, _> = existing
        .into_iter()
        .map(|r| (r.workflow_id.clone(), r))
        .collect();
    let existing_ids: BTreeSet<String> = existing_by_id.keys().cloned().collect();
    let mut active_ids = BTreeSet::new();

    let manifest_bot_id = resolve_plugin_manifest_companion_bot_id(&verified_rec.manifest);
    let seed_owner_bot_id = options
        .owner_bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or(manifest_bot_id);

    for asset in &automations {
        let wf_id = plugin_scoped_workflow_id(&verified_rec.slug, &asset.spec.id);
        let (durable_wf, mode) = build_durable_workflow_for_plugin_automation(
            &verified_rec,
            asset,
            &verified_files,
            &wf_id,
        )?;
        let deliver_to_chat = options
            .default_deliver_to_chat
            .unwrap_or(asset.spec.deliver_to_chat);
        active_ids.insert(wf_id.clone());

        if let Some(prev_rec) = existing_by_id.get(&wf_id) {
            let has_existing_bot = prev_rec
                .owner_bot_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            let owner_bot_patch = if has_existing_bot {
                None
            } else {
                seed_owner_bot_id.clone().map(Some)
            };
            workflow_service
                .update_workflow(
                    &wf_id,
                    UpdateWorkflowInput {
                        name: Some(asset.spec.name.clone()),
                        description: Some(durable_wf.description.clone()),
                        mode: Some(mode),
                        workflow: Some(durable_wf),
                        schedule: Some(asset.spec.schedule.clone()),
                        misfire_policy: Some(asset.spec.misfire_policy.clone()),
                        enabled: Some(asset.spec.enabled),
                        target_chat_id: options.target_chat_id.map(Some),
                        deliver_to_chat: Some(deliver_to_chat),
                        source_plugin_app_id: Some(Some(app_id.to_string())),
                        source_plugin_automation_id: Some(Some(asset.spec.id.clone())),
                        has_plugin_ui: Some(has_plugin_ui),
                        owner_bot_id: owner_bot_patch,
                    },
                )
                .map_err(|e| format!("failed updating plugin workflow `{wf_id}`: {e}"))?;
            report.updated_workflow_ids.push(wf_id);
        } else {
            workflow_service
                .create_workflow(CreateWorkflowInput {
                    owner_bot_id: seed_owner_bot_id.clone(),
                    owner_user_id: options.owner_user_id.clone(),
                    target_chat_id: options.target_chat_id,
                    deliver_to_chat,
                    mode,
                    workflow: durable_wf,
                    schedule: asset.spec.schedule.clone(),
                    misfire_policy: asset.spec.misfire_policy.clone(),
                    enabled: asset.spec.enabled,
                    source_plugin_app_id: Some(app_id.to_string()),
                    source_plugin_automation_id: Some(asset.spec.id.clone()),
                    has_plugin_ui,
                })
                .map_err(|e| format!("failed registering plugin workflow `{wf_id}`: {e}"))?;
            report.registered_workflow_ids.push(wf_id);
        }
    }

    for stale_id in existing_ids.difference(&active_ids) {
        let _ = workflow_service
            .delete_workflow(stale_id)
            .map_err(|e| format!("failed removing stale plugin workflow `{stale_id}`: {e}"))?;
        report.removed_workflow_ids.push(stale_id.clone());
    }

    Ok(report)
}

fn resolve_plugin_manifest_companion_bot_id(
    manifest: &super::manifest::FabushiAppManifestV1,
) -> Option<String> {
    if let Some(bot_uid) = manifest.author.creator_bot_user_id.filter(|id| *id > 0) {
        return Some(bot_uid.to_string());
    }
    manifest
        .compat
        .as_ref()
        .and_then(|c| c.bot_username.as_deref())
        .map(|u| u.trim().trim_start_matches('@').trim())
        .filter(|u| !u.is_empty())
        .map(ToString::to_string)
}

/// Enables or disables all scheduled workflows owned by `app_id` (e.g. when disabling,
/// quarantining, or re-enabling an installed plugin).
pub fn set_plugin_automations_enabled(
    workflow_service: &FabushiWorkflowService,
    app_id: &str,
    enabled: bool,
) -> Result<Vec<String>, String> {
    let owned = workflow_service
        .list_workflows_by_plugin(app_id)
        .map_err(|e| format!("failed listing workflows for plugin `{app_id}`: {e}"))?;
    let mut affected = Vec::new();
    for rec in owned {
        let res = if enabled {
            workflow_service.resume_workflow(&rec.workflow_id)
        } else {
            workflow_service.pause_workflow(&rec.workflow_id)
        };
        res.map_err(|e| {
            format!(
                "failed setting enabled={enabled} for plugin workflow `{}`: {e}",
                rec.workflow_id
            )
        })?;
        affected.push(rec.workflow_id);
    }
    Ok(affected)
}

/// Permanently removes all workflows, scheduler jobs, and managed scripts owned by `app_id`
/// (e.g. when uninstalling a `.zip` plugin).
pub fn remove_plugin_automations(
    workflow_service: &FabushiWorkflowService,
    app_id: &str,
) -> Result<Vec<String>, String> {
    let owned = workflow_service
        .list_workflows_by_plugin(app_id)
        .map_err(|e| format!("failed listing workflows for plugin `{app_id}`: {e}"))?;
    let mut removed = Vec::new();
    for rec in owned {
        if workflow_service
            .delete_workflow(&rec.workflow_id)
            .map_err(|e| format!("failed deleting plugin workflow `{}`: {e}", rec.workflow_id))?
        {
            removed.push(rec.workflow_id);
        }
    }
    Ok(removed)
}

/// One-call convenience helper that installs any standard `.zip`/`.tar.gz`/`.tar`/`.fapp` plugin
/// archive into `installer` AND registers/syncs all of its declared automations into
/// `workflow_service` + `FabushiScheduler`.
pub fn install_standard_archive_and_sync_automations(
    installer: &FabushiAppInstaller,
    workflow_service: &FabushiWorkflowService,
    raw_bytes: &[u8],
    file_name_hint: Option<&str>,
    policy: &FappVerificationPolicy,
    options: &InstallOptions,
    sync_options: &PluginAutomationSyncOptions,
) -> Result<(InstallOutcome, NormalizedPluginPackage, PluginAutomationSyncReport), String> {
    let (outcome, normalized) = installer
        .install_standard_archive(raw_bytes, file_name_hint, policy, options)
        .map_err(|e| format!("plugin installation failed: {e}"))?;
    let sync_report = sync_installed_plugin_automations(
        installer,
        workflow_service,
        &outcome.record.app_id,
        sync_options,
    )?;
    Ok((outcome, normalized, sync_report))
}

/// Production [`WorkflowWasmBackend`] adapter executing cross-platform `RunOp::WasmAutomation`
/// steps headlessly inside `HostBridgeDispatcher`'s zero-JIT `wasmi` sandbox via
/// `HeadlessWasmOp::ScheduledRun`.
pub struct HostBridgeWorkflowWasmBackend {
    dispatcher: Arc<HostBridgeDispatcher>,
}

impl HostBridgeWorkflowWasmBackend {
    pub fn new(dispatcher: Arc<HostBridgeDispatcher>) -> Self {
        Self { dispatcher }
    }

    pub fn dispatcher(&self) -> &Arc<HostBridgeDispatcher> {
        &self.dispatcher
    }
}

#[async_trait]
impl WorkflowWasmBackend for HostBridgeWorkflowWasmBackend {
    async fn run_wasm_automation(
        &self,
        req: &WasmAutomationRequest,
    ) -> Result<WasmAutomationOutcome, String> {
        let dispatcher = Arc::clone(&self.dispatcher);
        let app_id = req.app_id.clone();
        let automation_id = req.automation_id.clone();
        let run_id = req.run_id.clone();
        let node_id = req.node_id.clone();
        let mut trigger_payload = req.trigger_payload.clone();
        if req.dry_run {
            if let Some(obj) = trigger_payload.as_object_mut() {
                obj.insert("dry_run".to_string(), Value::Bool(true));
            } else {
                trigger_payload = json!({ "dry_run": true, "payload": trigger_payload });
            }
        }
        let params_val = serde_json::to_value(&req.params).unwrap_or_else(|_| json!({}));

        let outcome = tokio::task::spawn_blocking(move || {
            dispatcher.invoke_headless_scheduled_run(
                &app_id,
                &automation_id,
                trigger_payload,
                params_val,
            )
        })
        .await
        .map_err(|e| format!("WASM scheduled automation task panicked: {e}"))?;

        match outcome {
            HeadlessWasmOutcome::Executed(exec) => {
                Ok(map_headless_wasm_result_to_workflow_outcome(
                    &run_id,
                    &node_id,
                    exec.result,
                    exec.fuel_consumed,
                    exec.state_mutated,
                ))
            }
            HeadlessWasmOutcome::FallbackToWebMcp { reason, detail } => Err(format!(
                "WASM automation `{}` for `{}` cannot run headlessly ({reason:?}): {detail}",
                req.automation_id, req.app_id
            )),
            HeadlessWasmOutcome::ToolError(err) => {
                Err(format!("WASM automation `{}` error: {err}", req.automation_id))
            }
            HeadlessWasmOutcome::SandboxFault(err) => Err(format!(
                "WASM automation `{}` sandbox fault: {err}",
                req.automation_id
            )),
        }
    }
}

fn map_headless_wasm_result_to_workflow_outcome(
    run_id: &str,
    node_id: &str,
    result: Value,
    fuel_consumed: u64,
    state_mutated: bool,
) -> WasmAutomationOutcome {
    let exit_code = result
        .get("exit_code")
        .or_else(|| result.get("exitCode"))
        .and_then(Value::as_i64);
    let status = result
        .get("status")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    let skipped_flag = result.get("skipped").and_then(Value::as_bool) == Some(true);

    if exit_code == Some(10)
        || skipped_flag
        || matches!(status.as_deref(), Some("no_op" | "noop" | "skipped"))
    {
        let reason = result
            .get("summary")
            .or_else(|| result.get("reason"))
            .or_else(|| result.get("message"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("WASM automation reported no changes (NO_OP)")
            .to_string();
        return WasmAutomationOutcome::Skipped {
            reason,
            output: result,
            fuel_consumed,
        };
    }

    if exit_code == Some(20)
        || matches!(
            status.as_deref(),
            Some("needs_human" | "checkpoint" | "paused_for_takeover")
        )
    {
        let reason = result
            .get("checkpoint_reason")
            .or_else(|| result.get("checkpointReason"))
            .or_else(|| result.get("reason"))
            .or_else(|| result.get("summary"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("WASM automation requested human takeover")
            .to_string();
        let page_url = result
            .get("checkpoint_url")
            .or_else(|| result.get("checkpointUrl"))
            .or_else(|| result.get("page_url"))
            .or_else(|| result.get("url"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        return WasmAutomationOutcome::NeedsHuman(TakeoverRequest {
            run_id: run_id.to_string(),
            node_id: node_id.to_string(),
            reason,
            page_url,
            remote_stream_hint: None,
            checkpoint_kind: Some("wasm_automation_checkpoint".to_string()),
            screenshot_path: None,
            step_index: None,
        });
    }

    let summary = result
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let markdown = result
        .get("markdown")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let notify = result
        .get("notify")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    WasmAutomationOutcome::Completed {
        output: result,
        summary,
        markdown,
        notify,
        fuel_consumed,
        state_mutated,
    }
}
