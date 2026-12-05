//! Deterministic zero-token `RunOp` micro-operation execution helpers for [`DurableWorkflowEngine`].

use std::collections::{BTreeMap, HashSet};

use serde_json::{Value, json};

use crate::workflows::browser_bridge::{
    BrowserRunOutcome, ExecutionSurface, select_browser_route,
};
use crate::workflows::expr::{
    EvalContext, extract_path, navigate_json, redact_secrets_in_value, resolve_template,
    resolve_value,
};
use crate::workflows::model::{DurableWorkflow, RunOp, TakeoverRequest, WorkflowRunState};
use crate::workflows::runtime::DurableWorkflowEngine;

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
        locals: &mut BTreeMap<String, Value>,
        kv_live: &mut BTreeMap<String, Value>,
        item: Option<&Value>,
        surface: ExecutionSurface,
        secret_fn: &dyn Fn(&str) -> Option<String>,
        touched_secrets: &mut Vec<String>,
    ) -> Result<OpOutcome, String> {
        let ctx = EvalContext {
            trigger: &state.trigger_payload,
            steps: &state.step_outputs,
            locals,
            kv: kv_live,
            item,
            secret_resolver: secret_fn,
        };

        match op {
            RunOp::Transform { value, output_key } => {
                let resolved = resolve_value(value, &ctx);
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
                    .tool_executor
                    .as_ref()
                    .ok_or_else(|| format!("no ToolExecutor configured for `{tool_name}`"))?;
                let resolved = resolve_value(args, &ctx);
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
                    .http_client
                    .as_ref()
                    .ok_or_else(|| "no WorkflowHttpClient configured for HttpFetch".to_string())?;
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
                let (resolved_key, s) = resolve_template(key, &ctx);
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
                let (resolved_key, s) = resolve_template(key, &ctx);
                touched_secrets.extend(s);
                let resolved = resolve_value(value, &ctx);
                touched_secrets.extend(resolved.resolved_secrets);
                let safe_val = redact_secrets_in_value(&resolved.value, touched_secrets);
                self.store
                    .kv_set(&workflow.workflow_id, &resolved_key, &safe_val)
                    .map_err(|e| e.to_string())?;
                kv_live.insert(resolved_key, safe_val.clone());
                Ok(OpOutcome::Value(safe_val))
            }
            RunOp::KvDedupe {
                items_expr,
                id_path,
                state_key,
                max_seen,
                output_key,
            } => {
                let mut s = Vec::new();
                let raw_items =
                    extract_path(items_expr, &ctx, &mut s).unwrap_or(Value::Array(vec![]));
                touched_secrets.extend(s);
                let items = raw_items
                    .as_array()
                    .ok_or_else(|| format!("KvDedupe `{items_expr}` did not evaluate to an array"))?;

                let mut seen_list: Vec<String> = self
                    .store
                    .kv_get(&workflow.workflow_id, state_key)
                    .map_err(|e| e.to_string())?
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                let mut seen_set: HashSet<String> = seen_list.iter().cloned().collect();

                let mut unseen = Vec::new();
                for entry in items {
                    let id_str = navigate_json(entry, id_path)
                        .map(|v| match v {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        })
                        .unwrap_or_else(|| entry.to_string());
                    if seen_set.insert(id_str.clone()) {
                        seen_list.push(id_str);
                        unseen.push(entry.clone());
                    }
                }
                if seen_list.len() > *max_seen && *max_seen > 0 {
                    let drop_count = seen_list.len() - *max_seen;
                    seen_list.drain(0..drop_count);
                }
                let seen_json = serde_json::to_value(&seen_list).map_err(|e| e.to_string())?;
                self.store
                    .kv_set(&workflow.workflow_id, state_key, &seen_json)
                    .map_err(|e| e.to_string())?;
                kv_live.insert(state_key.clone(), seen_json);

                let out = Value::Array(unseen);
                locals.insert(output_key.clone(), out.clone());
                Ok(OpOutcome::Value(out))
            }
            RunOp::ForEach {
                items_expr,
                body,
                output_key,
            } => {
                let mut s = Vec::new();
                let raw_items =
                    extract_path(items_expr, &ctx, &mut s).unwrap_or(Value::Array(vec![]));
                touched_secrets.extend(s);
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
                            locals,
                            kv_live,
                            Some(elem),
                            surface,
                            secret_fn,
                            touched_secrets,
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
                output_key,
            } => {
                let resolved_route = select_browser_route(
                    *route,
                    surface,
                    *has_http_fallback,
                    self.has_remote_daemon,
                )
                .map_err(|e| e.to_string())?;
                let backend = self.browser_backend.as_ref().ok_or_else(|| {
                    "no WorkflowBrowserBackend configured for BrowserScript".to_string()
                })?;

                let mut resolved_params = BTreeMap::new();
                for (k, v) in params {
                    let (rv, s) = resolve_template(v, &ctx);
                    touched_secrets.extend(s);
                    resolved_params.insert(k.clone(), rv);
                }

                match backend
                    .run_script(&state.run_id, node_id, resolved_route, app, &resolved_params)
                    .await?
                {
                    BrowserRunOutcome::Completed { route, extracted } => {
                        let val = json!({
                            "route": route,
                            "extracted": extracted,
                        });
                        if let Some(key) = output_key {
                            locals.insert(key.clone(), val.clone());
                        }
                        Ok(OpOutcome::Value(val))
                    }
                    BrowserRunOutcome::HumanCheckpointRequired(req) => {
                        Ok(OpOutcome::PauseTakeover(req))
                    }
                }
            }
            RunOp::Sleep { duration_ms } => Ok(OpOutcome::PauseSleep {
                duration_ms: *duration_ms,
            }),
            RunOp::WaitEvent { event_key } => {
                let (resolved_key, s) = resolve_template(event_key, &ctx);
                touched_secrets.extend(s);
                Ok(OpOutcome::PauseEvent {
                    event_key: resolved_key,
                })
            }
        }
    }
}
