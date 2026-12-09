//! Deterministic zero-token `RunOp` micro-operation execution helpers for [`DurableWorkflowEngine`].

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};

use crate::atomic_io::truncate_utf8_bytes;
use crate::security::sandbox::{SandboxProfile, SupervisedChild, SupervisedCommandSpec};
use crate::workflows::browser_bridge::{
    BrowserRunOutcome, BrowserRunRequest, ExecutionSurface, select_browser_route,
};
use crate::workflows::computer_bridge::{ComputerRunRequest, ComputerWorkflowStatus};
use crate::workflows::expr::{
    EvalContext, extract_path, navigate_json, redact_secrets_in_str, redact_secrets_in_value,
    resolve_template, resolve_value,
};
use crate::workflows::model::{DurableWorkflow, RunOp, TakeoverRequest, WorkflowRunState};
use crate::workflows::runtime::DurableWorkflowEngine;
use crate::workflows::script_store::{ensure_workflow_screenshot_dir, prepare_script_execution};

const MAX_FOREACH_DEPTH: usize = 16;
const MAX_TRACE_PREVIEW_BYTES: usize = 2_048;

/// Side-channel telemetry captured across `RunOp`s within a single `Run` node for [`NodeExecutionTrace`].
#[derive(Debug, Default, Clone)]
pub(crate) struct RunNodeTelemetry {
    pub exit_code: Option<i32>,
    pub stdout_preview: Option<String>,
    pub stderr_preview: Option<String>,
    pub screenshot_path: Option<String>,
}

pub(crate) enum OpOutcome {
    Value(Value),
    PauseTakeover(TakeoverRequest),
    PauseSleep { duration_ms: u64 },
    PauseEvent { event_key: String },
}

impl DurableWorkflowEngine {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_run_op(
        &self,
        workflow: &DurableWorkflow,
        state: &WorkflowRunState,
        node_id: &str,
        op: &RunOp,
        max_loop_items: usize,
        loop_depth: usize,
        remaining_op_budget: &mut usize,
        locals: &mut BTreeMap<String, Value>,
        kv_live: &mut BTreeMap<String, Value>,
        item: Option<&Value>,
        surface: ExecutionSurface,
        secret_fn: &(dyn Fn(&str) -> Option<String> + Sync),
        touched_secrets: &mut Vec<String>,
        telemetry: &mut RunNodeTelemetry,
    ) -> Result<OpOutcome, String> {
        if *remaining_op_budget == 0 {
            return Err("Run block exceeded cumulative micro-op execution budget".to_string());
        }
        *remaining_op_budget -= 1;

        match op {
            RunOp::Transform { value, output_key } => {
                let resolved = {
                    let ctx = EvalContext {
                        trigger: &state.trigger_payload,
                        steps: &state.step_outputs,
                        locals,
                        kv: kv_live,
                        item,
                        secret_resolver: secret_fn,
                    };
                    resolve_value(value, &ctx)
                };
                touched_secrets.extend(resolved.resolved_secrets);
                if let Some(key) = output_key {
                    locals.insert(key.clone(), resolved.value.clone());
                }
                Ok(OpOutcome::Value(resolved.value))
            }
            RunOp::ToolCall {
                tool_name,
                args,
                output_key,
            } => {
                let exec = self
                    .backends
                    .tool_executor()
                    .ok_or_else(|| format!("no ToolExecutor configured for `{tool_name}`"))?;
                let resolved = {
                    let ctx = EvalContext {
                        trigger: &state.trigger_payload,
                        steps: &state.step_outputs,
                        locals,
                        kv: kv_live,
                        item,
                        secret_resolver: secret_fn,
                    };
                    resolve_value(args, &ctx)
                };
                touched_secrets.extend(resolved.resolved_secrets);
                let result = exec
                    .execute(&state.run_id, tool_name, resolved.value)
                    .await?;
                if let Some(key) = output_key {
                    locals.insert(key.clone(), result.clone());
                }
                Ok(OpOutcome::Value(result))
            }
            RunOp::HttpFetch {
                method,
                url,
                headers,
                body,
                output_key,
            } => {
                let client = self
                    .backends
                    .http_client()
                    .ok_or_else(|| "no WorkflowHttpClient configured for HttpFetch".to_string())?;
                let (resolved_url, resolved_headers, resolved_body) = {
                    let ctx = EvalContext {
                        trigger: &state.trigger_payload,
                        steps: &state.step_outputs,
                        locals,
                        kv: kv_live,
                        item,
                        secret_resolver: secret_fn,
                    };
                    let (resolved_url, s1) = resolve_template(url, &ctx);
                    touched_secrets.extend(s1);
                    let mut resolved_headers = BTreeMap::new();
                    for (k, v) in headers {
                        let (rv, sh) = resolve_template(v, &ctx);
                        touched_secrets.extend(sh);
                        resolved_headers.insert(k.clone(), rv);
                    }
                    let resolved_body = body.as_ref().map(|b| {
                        let r = resolve_value(b, &ctx);
                        touched_secrets.extend(r.resolved_secrets);
                        r.value
                    });
                    (resolved_url, resolved_headers, resolved_body)
                };
                let result = client
                    .fetch(method, &resolved_url, &resolved_headers, resolved_body.as_ref())
                    .await?;
                if let Some(key) = output_key {
                    locals.insert(key.clone(), result.clone());
                }
                Ok(OpOutcome::Value(result))
            }
            RunOp::KvGet {
                key,
                default,
                output_key,
            } => {
                let (resolved_key, s) = {
                    let ctx = EvalContext {
                        trigger: &state.trigger_payload,
                        steps: &state.step_outputs,
                        locals,
                        kv: kv_live,
                        item,
                        secret_resolver: secret_fn,
                    };
                    resolve_template(key, &ctx)
                };
                touched_secrets.extend(s);
                let val = self
                    .store
                    .kv_get(&workflow.workflow_id, &resolved_key)
                    .map_err(|e| e.to_string())?
                    .or_else(|| default.clone())
                    .unwrap_or(Value::Null);
                kv_live.insert(resolved_key, val.clone());
                locals.insert(output_key.clone(), val.clone());
                Ok(OpOutcome::Value(val))
            }
            RunOp::KvSet { key, value } => {
                let (resolved_key, resolved) = {
                    let ctx = EvalContext {
                        trigger: &state.trigger_payload,
                        steps: &state.step_outputs,
                        locals,
                        kv: kv_live,
                        item,
                        secret_resolver: secret_fn,
                    };
                    let (rk, s) = resolve_template(key, &ctx);
                    touched_secrets.extend(s);
                    let r = resolve_value(value, &ctx);
                    (rk, r)
                };
                touched_secrets.extend(resolved.resolved_secrets);
                let safe_key = redact_secrets_in_str(&resolved_key, touched_secrets);
                let safe_val = redact_secrets_in_value(&resolved.value, touched_secrets);
                if !state.dry_run {
                    self.store
                        .kv_set(&workflow.workflow_id, &safe_key, &safe_val)
                        .map_err(|e| e.to_string())?;
                }
                kv_live.insert(safe_key, safe_val.clone());
                Ok(OpOutcome::Value(safe_val))
            }
            RunOp::KvDedupe {
                items_expr,
                id_path,
                state_key,
                max_seen,
                output_key,
            } => {
                let raw_items = {
                    let ctx = EvalContext {
                        trigger: &state.trigger_payload,
                        steps: &state.step_outputs,
                        locals,
                        kv: kv_live,
                        item,
                        secret_resolver: secret_fn,
                    };
                    let mut s = Vec::new();
                    let raw =
                        extract_path(items_expr, &ctx, &mut s).unwrap_or(Value::Array(vec![]));
                    touched_secrets.extend(s);
                    raw
                };
                let items = raw_items
                    .as_array()
                    .ok_or_else(|| format!("KvDedupe `{items_expr}` did not evaluate to an array"))?;

                let candidate_ids: Vec<String> = items
                    .iter()
                    .map(|entry| {
                        navigate_json(entry, id_path)
                            .map(|v| match v {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            })
                            .unwrap_or_else(|| entry.to_string())
                    })
                    .collect();

                let (unseen_indices, seen_json) = self
                    .store
                    .kv_dedupe_atomic(&workflow.workflow_id, state_key, &candidate_ids, *max_seen)
                    .map_err(|e| e.to_string())?;
                kv_live.insert(state_key.clone(), seen_json);

                let unseen: Vec<Value> = unseen_indices
                    .into_iter()
                    .filter_map(|idx| items.get(idx).cloned())
                    .collect();
                let out = Value::Array(unseen);
                locals.insert(output_key.clone(), out.clone());
                Ok(OpOutcome::Value(out))
            }
            RunOp::ForEach {
                items_expr,
                body,
                output_key,
            } => {
                if loop_depth >= MAX_FOREACH_DEPTH {
                    return Err(format!(
                        "ForEach nesting depth exceeded maximum ({MAX_FOREACH_DEPTH})"
                    ));
                }
                let raw_items = {
                    let ctx = EvalContext {
                        trigger: &state.trigger_payload,
                        steps: &state.step_outputs,
                        locals,
                        kv: kv_live,
                        item,
                        secret_resolver: secret_fn,
                    };
                    let mut s = Vec::new();
                    let raw =
                        extract_path(items_expr, &ctx, &mut s).unwrap_or(Value::Array(vec![]));
                    touched_secrets.extend(s);
                    raw
                };
                let items = raw_items
                    .as_array()
                    .ok_or_else(|| format!("ForEach `{items_expr}` did not evaluate to an array"))?
                    .clone();
                if items.len() > max_loop_items {
                    return Err(format!(
                        "ForEach exceeded max_loop_items ({} > {})",
                        items.len(),
                        max_loop_items
                    ));
                }

                let mut results = Vec::with_capacity(items.len());
                for elem in &items {
                    let mut iter_val = Value::Null;
                    for sub_op in body {
                        match Box::pin(self.execute_run_op(
                            workflow,
                            state,
                            node_id,
                            sub_op,
                            max_loop_items,
                            loop_depth + 1,
                            remaining_op_budget,
                            locals,
                            kv_live,
                            Some(elem),
                            surface,
                            secret_fn,
                            touched_secrets,
                            telemetry,
                        ))
                        .await?
                        {
                            OpOutcome::Value(v) => iter_val = v,
                            other => return Ok(other),
                        }
                    }
                    results.push(iter_val);
                }
                let out = Value::Array(results);
                if let Some(key) = output_key {
                    locals.insert(key.clone(), out.clone());
                }
                Ok(OpOutcome::Value(out))
            }
            RunOp::BrowserScript {
                app,
                params,
                route,
                has_http_fallback,
                session_namespace,
                auto_checkpoint_on_protected_page,
                output_key,
            } => {
                let resolved_route = select_browser_route(
                    *route,
                    surface,
                    *has_http_fallback,
                    self.backends.has_remote_daemon(),
                )
                .map_err(|e| e.to_string())?;
                let backend = self.backends.browser_backend().ok_or_else(|| {
                    "no WorkflowBrowserBackend configured for BrowserScript".to_string()
                })?;

                let resolved_params = {
                    let ctx = EvalContext {
                        trigger: &state.trigger_payload,
                        steps: &state.step_outputs,
                        locals,
                        kv: kv_live,
                        item,
                        secret_resolver: secret_fn,
                    };
                    let mut out_params = BTreeMap::new();
                    for (k, v) in params {
                        let (rv, s) = resolve_template(v, &ctx);
                        touched_secrets.extend(s);
                        out_params.insert(k.clone(), rv);
                    }
                    out_params
                };

                let screenshot_dir = self
                    .managed_scripts_root
                    .as_deref()
                    .and_then(|root| ensure_workflow_screenshot_dir(root, &workflow.workflow_id).ok());

                let req = BrowserRunRequest {
                    run_id: state.run_id.clone(),
                    workflow_id: workflow.workflow_id.clone(),
                    node_id: node_id.to_string(),
                    route: resolved_route,
                    app: app.clone(),
                    params: resolved_params,
                    session_namespace: session_namespace
                        .clone()
                        .or_else(|| Some(format!("wf:{}", workflow.workflow_id))),
                    dry_run: state.dry_run,
                    auto_checkpoint_on_protected_page: *auto_checkpoint_on_protected_page,
                    start_step_index: state.resume_browser_step_index.unwrap_or(0),
                    screenshot_dir,
                };

                match backend.run_script(&req).await? {
                    BrowserRunOutcome::Completed {
                        route,
                        extracted,
                        final_url,
                        step_traces,
                        screenshot_path,
                        host_facts,
                    } => {
                        if let Some(ref sp) = screenshot_path {
                            telemetry.screenshot_path = Some(sp.clone());
                        }
                        let val = json!({
                            "route": route,
                            "extracted": extracted,
                            "final_url": final_url,
                            "step_traces": step_traces,
                            "screenshot_path": screenshot_path,
                            "host_facts": host_facts,
                        });
                        if let Some(key) = output_key {
                            locals.insert(key.clone(), val.clone());
                        }
                        Ok(OpOutcome::Value(val))
                    }
                    BrowserRunOutcome::HumanCheckpointRequired(req) => {
                        if let Some(ref sp) = req.screenshot_path {
                            telemetry.screenshot_path = Some(sp.clone());
                        }
                        Ok(OpOutcome::PauseTakeover(req))
                    }
                }
            }
            RunOp::ComputerScript {
                app,
                params,
                auto_checkpoint_on_blocked,
                output_key,
            } => {
                let backend = self.backends.computer_backend().ok_or_else(|| {
                    "no WorkflowComputerBackend configured for ComputerScript".to_string()
                })?;

                let resolved_params = {
                    let ctx = EvalContext {
                        trigger: &state.trigger_payload,
                        steps: &state.step_outputs,
                        locals,
                        kv: kv_live,
                        item,
                        secret_resolver: secret_fn,
                    };
                    let mut out_params = BTreeMap::new();
                    for (k, v) in params {
                        let (rv, s) = resolve_template(v, &ctx);
                        touched_secrets.extend(s);
                        out_params.insert(k.clone(), rv);
                    }
                    out_params
                };

                let rendered_app = app.render_with_params(&resolved_params);
                let computer_node_id = rendered_app
                    .computer_node_id
                    .clone()
                    .or_else(|| resolved_params.get("computer_node_id").cloned());
                let screenshot_dir = self
                    .managed_scripts_root
                    .as_deref()
                    .and_then(|root| ensure_workflow_screenshot_dir(root, &workflow.workflow_id).ok());

                let req = ComputerRunRequest {
                    run_id: state.run_id.clone(),
                    workflow_id: workflow.workflow_id.clone(),
                    node_id: node_id.to_string(),
                    owner_bot_id: state.owner_bot_id.clone(),
                    owner_user_id: state.owner_user_id.clone(),
                    computer_node_id,
                    surface,
                    app: rendered_app,
                    params: resolved_params,
                    dry_run: state.dry_run,
                    auto_checkpoint_on_blocked: *auto_checkpoint_on_blocked,
                    start_step_index: state.resume_browser_step_index.unwrap_or(0),
                    screenshot_dir,
                };

                let outcome = backend.run_computer_script(&req).await?;
                if let Some(ref sp) = outcome.screenshot_path {
                    telemetry.screenshot_path = Some(sp.clone());
                }
                match outcome.status {
                    ComputerWorkflowStatus::Completed => {
                        let val = json!({
                            "status": "completed",
                            "outputs": outcome.outputs,
                            "step_traces": outcome.step_traces,
                            "screenshot_path": outcome.screenshot_path,
                            "dry_run": state.dry_run,
                        });
                        if let Some(key) = output_key {
                            locals.insert(key.clone(), val.clone());
                        }
                        Ok(OpOutcome::Value(val))
                    }
                    ComputerWorkflowStatus::PausedCheckpoint => {
                        let mut takeover = outcome.checkpoint.unwrap_or_else(|| TakeoverRequest {
                            run_id: state.run_id.clone(),
                            node_id: node_id.to_string(),
                            reason: outcome.error.clone().unwrap_or_else(|| {
                                "Computer automation paused: OS permission, screen lock, or kill-switch blocked execution".to_string()
                            }),
                            page_url: None,
                            remote_stream_hint: None,
                            checkpoint_kind: Some("computer_blocked".to_string()),
                            screenshot_path: outcome.screenshot_path.clone(),
                            step_index: Some(req.start_step_index),
                        });
                        if takeover.checkpoint_kind.is_none() {
                            takeover.checkpoint_kind = Some("computer_blocked".to_string());
                        }
                        if let Some(ref sp) = takeover.screenshot_path {
                            telemetry.screenshot_path = Some(sp.clone());
                        }
                        if *auto_checkpoint_on_blocked {
                            Ok(OpOutcome::PauseTakeover(takeover))
                        } else {
                            Err(takeover.reason)
                        }
                    }
                    ComputerWorkflowStatus::Failed => Err(outcome
                        .error
                        .unwrap_or_else(|| "computer workflow script failed".to_string())),
                }
            }
            RunOp::Sleep { duration_ms } => Ok(OpOutcome::PauseSleep {
                duration_ms: *duration_ms,
            }),
            RunOp::ShellScript {
                program,
                args,
                interpreter,
                inline_script,
                cwd,
                env,
                timeout_secs,
                allow_workspace_write,
                output_key,
            } => {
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
                    let mut env_pairs = Vec::with_capacity(env.len() + 5);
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
                    interpreter.as_deref(),
                    inline_script.as_deref(),
                    resolved_cwd.as_deref(),
                )?;

                let profile = if *allow_workspace_write {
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

                // Hydrate safe login-shell PATH and Fabushi workflow context env vars.
                let mut final_env = vec![
                    ("PATH".to_string(), prepared.hydrated_path),
                    ("FABUSHI_WORKFLOW_ID".to_string(), workflow.workflow_id.clone()),
                    ("FABUSHI_RUN_ID".to_string(), state.run_id.clone()),
                    (
                        "FABUSHI_WORKFLOW_DRY_RUN".to_string(),
                        if state.dry_run { "1" } else { "0" }.to_string(),
                    ),
                    (
                        "FABUSHI_WORKFLOW_WORKDIR".to_string(),
                        prepared.workdir.to_string_lossy().to_string(),
                    ),
                ];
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
                if !stderr.is_empty() {
                    let safe = redact_secrets_in_str(&stderr, touched_secrets);
                    telemetry.stderr_preview =
                        Some(truncate_utf8_bytes(&safe, MAX_TRACE_PREVIEW_BYTES).to_string());
                }

                if let Some(reason) = out.timed_out {
                    return Err(format!(
                        "ShellScript timed out ({reason:?}): {}",
                        redact_secrets_in_str(stderr.trim(), touched_secrets)
                    ));
                }
                if out.exit_code != Some(0) {
                    return Err(format!(
                        "ShellScript exited with code {:?}: {}",
                        out.exit_code,
                        redact_secrets_in_str(stderr.trim(), touched_secrets)
                    ));
                }
                let val = json!({
                    "exit_code": out.exit_code,
                    "stdout": stdout,
                    "stderr": stderr,
                    "stdout_truncated": out.stdout_truncated,
                    "stderr_truncated": out.stderr_truncated,
                    "elapsed_ms": out.elapsed.as_millis() as u64,
                    "script_path": prepared.script_path.as_ref().map(|p| p.to_string_lossy().to_string()),
                    "workdir": prepared.workdir.to_string_lossy().to_string(),
                    "dry_run": state.dry_run,
                });
                if let Some(key) = output_key {
                    locals.insert(key.clone(), val.clone());
                }
                Ok(OpOutcome::Value(val))
            }
            RunOp::WaitEvent { event_key } => {
                let (resolved_key, s) = {
                    let ctx = EvalContext {
                        trigger: &state.trigger_payload,
                        steps: &state.step_outputs,
                        locals,
                        kv: kv_live,
                        item,
                        secret_resolver: secret_fn,
                    };
                    resolve_template(event_key, &ctx)
                };
                touched_secrets.extend(s);
                Ok(OpOutcome::PauseEvent {
                    event_key: resolved_key,
                })
            }
        }
    }
}
