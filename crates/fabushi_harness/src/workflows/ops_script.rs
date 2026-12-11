//! Execution helpers for `RunOp::ShellScript` (`fabushi.automation/v1` protocol + PEP 723)
//! and `RunOp::WasmAutomation` (`WorkflowWasmBackend`) inside [`DurableWorkflowEngine`].

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};

use crate::atomic_io::truncate_utf8_bytes;
use crate::security::sandbox::{SandboxProfile, SupervisedChild, SupervisedCommandSpec};
use crate::workflows::browser_bridge::ExecutionSurface;
use crate::workflows::expr::{EvalContext, redact_secrets_in_str, resolve_template};
use crate::workflows::model::{DurableWorkflow, TakeoverRequest, WorkflowRunState};
use crate::workflows::ops::{MAX_TRACE_PREVIEW_BYTES, OpOutcome, RunNodeTelemetry};
use crate::workflows::runtime::DurableWorkflowEngine;
use crate::workflows::script_protocol::{
    AUTOMATION_PROTOCOL_VERSION, AutomationExitCode, AutomationScriptOutput, ScriptIoSession,
};
use crate::workflows::script_store::{PreparedScriptExec, prepare_script_execution};
use crate::workflows::wasm_bridge::{WasmAutomationOutcome, WasmAutomationRequest};

impl DurableWorkflowEngine {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_shell_script_op(
        &self,
        workflow: &DurableWorkflow,
        state: &WorkflowRunState,
        node_id: &str,
        program: &str,
        args: &[String],
        interpreter: Option<&str>,
        inline_script: Option<&str>,
        cwd: Option<&str>,
        env: &BTreeMap<String, String>,
        timeout_secs: Option<u64>,
        allow_workspace_write: bool,
        output_key: Option<&str>,
        locals: &mut BTreeMap<String, Value>,
        kv_live: &BTreeMap<String, Value>,
        item: Option<&Value>,
        secret_fn: &(dyn Fn(&str) -> Option<String> + Sync),
        touched_secrets: &mut Vec<String>,
        telemetry: &mut RunNodeTelemetry,
    ) -> Result<OpOutcome, String> {
        let (resolved_program, resolved_args, resolved_cwd, extra_env) = {
            let ctx = EvalContext {
                trigger: &state.trigger_payload,
                steps: &state.step_outputs,
                locals,
                kv: kv_live,
                item,
                secret_resolver: secret_fn,
            };
            let (rp, sp) = resolve_template(program, &ctx);
            touched_secrets.extend(sp);
            let mut r_args = Vec::with_capacity(args.len());
            for a in args {
                let (ra, sa) = resolve_template(a, &ctx);
                touched_secrets.extend(sa);
                r_args.push(ra);
            }
            let r_cwd = match cwd {
                Some(dir) => {
                    let (rd, sd) = resolve_template(dir, &ctx);
                    touched_secrets.extend(sd);
                    Some(rd)
                }
                None => None,
            };
            let mut env_pairs = Vec::with_capacity(env.len() + 8);
            for (k, v) in env {
                let (rv, se) = resolve_template(v, &ctx);
                touched_secrets.extend(se);
                env_pairs.push((k.clone(), rv));
            }
            (rp, r_args, r_cwd, env_pairs)
        };

        let prepared = prepare_script_execution(
            self.managed_scripts_root.as_deref(),
            &workflow.workflow_id,
            node_id,
            &resolved_program,
            &resolved_args,
            interpreter,
            inline_script,
            resolved_cwd.as_deref(),
        )?;

        let io_session = ScriptIoSession::prepare(
            &self.store,
            &workflow.workflow_id,
            &state.run_id,
            node_id,
            &state.trigger_payload,
            &prepared.workdir,
            state.dry_run,
        )?;

        let profile = if allow_workspace_write {
            SandboxProfile::WorkspaceWrite
        } else {
            SandboxProfile::ReadOnly
        };
        let mut spec = SupervisedCommandSpec::new(
            prepared.program.clone(),
            prepared.args.clone(),
            prepared.workdir.clone(),
            profile,
        );
        spec.total_timeout = Duration::from_secs(timeout_secs.unwrap_or(60).clamp(1, 600));
        spec.stdin_file = Some(io_session.input_path().to_path_buf());
        spec.extra_writable_dirs
            .push(io_session.io_dir().to_path_buf());

        let mut final_env = vec![
            ("PATH".to_string(), prepared.hydrated_path.clone()),
            (
                "FABUSHI_PROTOCOL".to_string(),
                AUTOMATION_PROTOCOL_VERSION.to_string(),
            ),
            ("FABUSHI_WORKFLOW_ID".to_string(), workflow.workflow_id.clone()),
            ("FABUSHI_RUN_ID".to_string(), state.run_id.clone()),
            ("FABUSHI_NODE_ID".to_string(), node_id.to_string()),
            (
                "FABUSHI_WORKFLOW_DRY_RUN".to_string(),
                if state.dry_run { "1" } else { "0" }.to_string(),
            ),
            (
                "FABUSHI_WORKFLOW_WORKDIR".to_string(),
                prepared.workdir.to_string_lossy().to_string(),
            ),
        ];
        final_env.extend(io_session.env_vars());
        final_env.extend(extra_env);
        spec.extra_env = final_env;

        let child = SupervisedChild::spawn(&spec)
            .map_err(|e| format!("ShellScript spawn failed: {e}"))?;
        let out = child
            .wait_with_bounded_output()
            .await
            .map_err(|e| format!("ShellScript execution failed: {e}"))?;

        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        telemetry.exit_code = out.exit_code;
        if !stdout.is_empty() {
            let safe = redact_secrets_in_str(&stdout, touched_secrets);
            telemetry.stdout_preview =
                Some(truncate_utf8_bytes(&safe, MAX_TRACE_PREVIEW_BYTES).to_string());
        }
        let stderr_with_note = match (&prepared.pep723_note, stderr.trim().is_empty()) {
            (Some(note), true) => format!("[pep723] {note}"),
            (Some(note), false) => format!("[pep723] {note}\n{stderr}"),
            (None, _) => stderr.clone(),
        };
        if !stderr_with_note.is_empty() {
            let safe = redact_secrets_in_str(&stderr_with_note, touched_secrets);
            telemetry.stderr_preview =
                Some(truncate_utf8_bytes(&safe, MAX_TRACE_PREVIEW_BYTES).to_string());
        }

        if let Some(reason) = out.timed_out {
            return Err(format!(
                "ShellScript timed out ({reason:?}): {}",
                redact_secrets_in_str(stderr.trim(), touched_secrets)
            ));
        }

        match AutomationExitCode::classify(out.exit_code) {
            AutomationExitCode::Failed(_) => Err(format!(
                "ShellScript exited with code {:?}: {}",
                out.exit_code,
                redact_secrets_in_str(stderr.trim(), touched_secrets)
            )),
            AutomationExitCode::Completed => {
                let (script_out, output_source) = io_session.read_structured_output(&stdout)?;
                let state_updated = io_session.commit_state_if_modified(
                    &self.store,
                    &workflow.workflow_id,
                    state.dry_run,
                    touched_secrets,
                )?;
                if let Some(ref parsed) = script_out {
                    if let Some(img) = parsed.first_image_artifact_path() {
                        telemetry.screenshot_path = Some(img);
                    }
                }
                let val = build_script_result_json(
                    &prepared,
                    out.exit_code,
                    &stdout,
                    &stderr,
                    out.stdout_truncated,
                    out.stderr_truncated,
                    out.elapsed.as_millis() as u64,
                    state.dry_run,
                    "completed",
                    output_source,
                    script_out.as_ref(),
                    state_updated,
                );
                if let Some(key) = output_key {
                    locals.insert(key.to_string(), val.clone());
                }
                Ok(OpOutcome::Value(val))
            }
            AutomationExitCode::NoOpSkipped => {
                let (script_out, output_source) = io_session.read_structured_output(&stdout)?;
                let state_updated = io_session.commit_state_if_modified(
                    &self.store,
                    &workflow.workflow_id,
                    state.dry_run,
                    touched_secrets,
                )?;
                let reason = script_out
                    .as_ref()
                    .and_then(|o| {
                        o.summary
                            .as_deref()
                            .or(o.markdown.as_deref())
                            .or(o.status.as_deref())
                    })
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("No-op skipped (exit 10)")
                    .to_string();
                let mut val = build_script_result_json(
                    &prepared,
                    out.exit_code,
                    &stdout,
                    &stderr,
                    out.stdout_truncated,
                    out.stderr_truncated,
                    out.elapsed.as_millis() as u64,
                    state.dry_run,
                    "skipped",
                    output_source,
                    script_out.as_ref(),
                    state_updated,
                );
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("notify".to_string(), Value::Bool(false));
                    obj.insert("reason".to_string(), Value::String(reason.clone()));
                }
                if let Some(key) = output_key {
                    locals.insert(key.to_string(), val.clone());
                }
                Ok(OpOutcome::SkipRun {
                    reason,
                    output: val,
                })
            }
            AutomationExitCode::NeedsHuman => {
                let (script_out, _output_source) = io_session.read_structured_output(&stdout)?;
                let _ = io_session.commit_state_if_modified(
                    &self.store,
                    &workflow.workflow_id,
                    state.dry_run,
                    touched_secrets,
                )?;
                let reason = script_out
                    .as_ref()
                    .and_then(|o| {
                        o.checkpoint_reason
                            .as_deref()
                            .or(o.summary.as_deref())
                            .or(o.markdown.as_deref())
                    })
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Script requested human intervention (exit 20)")
                    .to_string();
                let page_url = script_out
                    .as_ref()
                    .and_then(|o| o.checkpoint_url.clone())
                    .filter(|s| !s.trim().is_empty());
                let screenshot_path = script_out
                    .as_ref()
                    .and_then(AutomationScriptOutput::first_image_artifact_path);
                if let Some(ref sp) = screenshot_path {
                    telemetry.screenshot_path = Some(sp.clone());
                }
                Ok(OpOutcome::PauseTakeover(TakeoverRequest {
                    run_id: state.run_id.clone(),
                    node_id: node_id.to_string(),
                    reason,
                    page_url,
                    remote_stream_hint: None,
                    checkpoint_kind: Some("script_needs_human".to_string()),
                    screenshot_path,
                    step_index: None,
                }))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_wasm_automation_op(
        &self,
        workflow: &DurableWorkflow,
        state: &WorkflowRunState,
        node_id: &str,
        app_id: &str,
        automation_id: &str,
        params: &BTreeMap<String, String>,
        output_key: Option<&str>,
        locals: &mut BTreeMap<String, Value>,
        kv_live: &BTreeMap<String, Value>,
        item: Option<&Value>,
        surface: ExecutionSurface,
        secret_fn: &(dyn Fn(&str) -> Option<String> + Sync),
        touched_secrets: &mut Vec<String>,
        telemetry: &mut RunNodeTelemetry,
    ) -> Result<OpOutcome, String> {
        let backend = self.backends.wasm_backend().ok_or_else(|| {
            "no WorkflowWasmBackend configured for WasmAutomation".to_string()
        })?;

        let (resolved_app_id, resolved_automation_id, resolved_params) = {
            let ctx = EvalContext {
                trigger: &state.trigger_payload,
                steps: &state.step_outputs,
                locals,
                kv: kv_live,
                item,
                secret_resolver: secret_fn,
            };
            let (ra, s1) = resolve_template(app_id, &ctx);
            touched_secrets.extend(s1);
            let (rid, s2) = resolve_template(automation_id, &ctx);
            touched_secrets.extend(s2);
            let mut out_params = BTreeMap::new();
            for (k, v) in params {
                let (rv, sp) = resolve_template(v, &ctx);
                touched_secrets.extend(sp);
                out_params.insert(k.clone(), rv);
            }
            (ra, rid, out_params)
        };

        let req = WasmAutomationRequest {
            run_id: state.run_id.clone(),
            workflow_id: workflow.workflow_id.clone(),
            node_id: node_id.to_string(),
            app_id: resolved_app_id.clone(),
            automation_id: resolved_automation_id.clone(),
            params: resolved_params,
            trigger_payload: state.trigger_payload.clone(),
            dry_run: state.dry_run,
            surface,
        };

        match backend.run_wasm_automation(&req).await? {
            WasmAutomationOutcome::Completed {
                output,
                summary,
                markdown,
                notify,
                fuel_consumed,
                state_mutated,
            } => {
                telemetry.exit_code = Some(0);
                let val = json!({
                    "protocol": AUTOMATION_PROTOCOL_VERSION,
                    "status": "completed",
                    "app_id": resolved_app_id,
                    "automation_id": resolved_automation_id,
                    "output": output,
                    "summary": summary,
                    "markdown": markdown,
                    "notify": notify,
                    "fuel_consumed": fuel_consumed,
                    "state_mutated": state_mutated,
                    "dry_run": state.dry_run,
                });
                if let Some(key) = output_key {
                    locals.insert(key.to_string(), val.clone());
                }
                Ok(OpOutcome::Value(val))
            }
            WasmAutomationOutcome::Skipped {
                reason,
                output,
                fuel_consumed,
            } => {
                telemetry.exit_code = Some(10);
                let val = json!({
                    "protocol": AUTOMATION_PROTOCOL_VERSION,
                    "status": "skipped",
                    "app_id": resolved_app_id,
                    "automation_id": resolved_automation_id,
                    "reason": reason,
                    "output": output,
                    "notify": false,
                    "fuel_consumed": fuel_consumed,
                    "dry_run": state.dry_run,
                });
                if let Some(key) = output_key {
                    locals.insert(key.to_string(), val.clone());
                }
                Ok(OpOutcome::SkipRun {
                    reason,
                    output: val,
                })
            }
            WasmAutomationOutcome::NeedsHuman(mut takeover) => {
                telemetry.exit_code = Some(20);
                if takeover.run_id.trim().is_empty() {
                    takeover.run_id = state.run_id.clone();
                }
                if takeover.node_id.trim().is_empty() {
                    takeover.node_id = node_id.to_string();
                }
                if takeover.checkpoint_kind.is_none() {
                    takeover.checkpoint_kind = Some("wasm_needs_human".to_string());
                }
                if let Some(ref sp) = takeover.screenshot_path {
                    telemetry.screenshot_path = Some(sp.clone());
                }
                Ok(OpOutcome::PauseTakeover(takeover))
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_script_result_json(
    prepared: &PreparedScriptExec,
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
    stdout_truncated: bool,
    stderr_truncated: bool,
    elapsed_ms: u64,
    dry_run: bool,
    default_status: &str,
    output_source: &str,
    script_out: Option<&AutomationScriptOutput>,
    state_updated: bool,
) -> Value {
    let status = script_out
        .and_then(|o| o.status.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_status);
    let notify = script_out.map_or(true, AutomationScriptOutput::should_notify);

    let mut obj = serde_json::Map::new();
    obj.insert("protocol".to_string(), json!(AUTOMATION_PROTOCOL_VERSION));
    obj.insert("status".to_string(), json!(status));
    obj.insert("output_source".to_string(), json!(output_source));
    obj.insert("exit_code".to_string(), json!(exit_code));
    obj.insert("stdout".to_string(), json!(stdout));
    obj.insert("stderr".to_string(), json!(stderr));
    obj.insert("stdout_truncated".to_string(), json!(stdout_truncated));
    obj.insert("stderr_truncated".to_string(), json!(stderr_truncated));
    obj.insert("elapsed_ms".to_string(), json!(elapsed_ms));
    obj.insert(
        "script_path".to_string(),
        json!(
            prepared
                .script_path
                .as_ref()
                .map(|p| p.to_string_lossy().to_string())
        ),
    );
    obj.insert(
        "workdir".to_string(),
        json!(prepared.workdir.to_string_lossy().to_string()),
    );
    obj.insert("dry_run".to_string(), json!(dry_run));
    obj.insert("notify".to_string(), json!(notify));
    obj.insert("state_updated".to_string(), json!(state_updated));
    obj.insert("used_uv".to_string(), json!(prepared.used_uv));
    if let Some(ref meta) = prepared.pep723 {
        obj.insert("pep723".to_string(), json!(meta));
    }
    if let Some(ref note) = prepared.pep723_note {
        obj.insert("pep723_note".to_string(), json!(note));
    }
    if let Some(parsed) = script_out {
        if let Some(ref summary) = parsed.summary {
            obj.insert("summary".to_string(), json!(summary));
        }
        if let Some(ref markdown) = parsed.markdown {
            obj.insert("markdown".to_string(), json!(markdown));
        }
        if let Some(ref data) = parsed.data {
            obj.insert("data".to_string(), data.clone());
        }
        if !parsed.artifacts.is_empty() {
            obj.insert("artifacts".to_string(), json!(parsed.artifacts));
        }
        if let Some(ref reason) = parsed.checkpoint_reason {
            obj.insert("checkpoint_reason".to_string(), json!(reason));
        }
        if let Some(ref url) = parsed.checkpoint_url {
            obj.insert("checkpoint_url".to_string(), json!(url));
        }
    }
    Value::Object(obj)
}
