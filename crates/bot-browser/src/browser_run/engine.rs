//! Execution engine for multi-step [`super::BrowserRunRequest`] workflows with bounded `ForEach`,
//! conditional `IfVar`, `HardStopQuarantine`, real popup/dialog receipts, and round-end status line.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::steps::{
    RunTabRegistry, evaluate_if_var_condition, execute_single_step, interpolate_locator,
    interpolate_step, resolve_var_path,
};
use super::{
    ActionReceipt, BrowserRunGuard, BrowserRunRequest, BrowserRunResult, BrowserRunStep,
    BrowserRunStepAction, BrowserRunStepErrorPolicy, BrowserRunTabHost, GuardDecision,
    HardStopKind, HardStopQuarantine, HardStopReceipt, MAX_BROWSER_RUN_STEPS,
    MAX_CONTROL_FLOW_DEPTH, MAX_FOR_EACH_ITERATIONS, QuarantineOutput,
};
use crate::backend::BrowserSessionBackend;
use crate::round_status::{RoundStatusPage, RoundStatusTracker};
use crate::script_app::BrowserActionTrace;
use crate::types::{BotBrowserError, BrowserSnapshot, TakeoverReason};

const DEFAULT_SPACE_ID: u64 = 1;
const MAX_TOTAL_EXPANDED_STEPS: usize = 250;

/// Executes sandboxed, policy-checked multi-step [`BrowserRunRequest`] workflows.
pub struct BrowserRunEngine;

struct RunExecutionState {
    quarantine: HardStopQuarantine,
    variables: BTreeMap<String, Value>,
    completed_steps: usize,
    total_executed_steps: usize,
    last_snapshot: Option<BrowserSnapshot>,
    last_screenshot_b64: Option<String>,
    last_obs_seq: u64,
    trace: Option<BrowserActionTrace>,
    tracker: RoundStatusTracker,
    tab_registry: RunTabRegistry,
    active_backend_override: Option<Arc<dyn BrowserSessionBackend>>,
    fatal_error: Option<String>,
}

impl BrowserRunEngine {
    pub async fn execute(
        backend: &dyn BrowserSessionBackend,
        request: &BrowserRunRequest,
        guard: &dyn BrowserRunGuard,
    ) -> Result<BrowserRunResult, BotBrowserError> {
        Self::execute_inner(backend, None, request, guard).await
    }

    pub async fn execute_with_tab_host(
        backend: Arc<dyn BrowserSessionBackend>,
        tab_host: Option<Arc<dyn BrowserRunTabHost>>,
        request: &BrowserRunRequest,
        guard: &dyn BrowserRunGuard,
    ) -> Result<BrowserRunResult, BotBrowserError> {
        Self::execute_inner(backend.as_ref(), tab_host.as_deref(), request, guard).await
    }

    async fn execute_inner(
        initial_backend: &dyn BrowserSessionBackend,
        tab_host: Option<&dyn BrowserRunTabHost>,
        request: &BrowserRunRequest,
        guard: &dyn BrowserRunGuard,
    ) -> Result<BrowserRunResult, BotBrowserError> {
        let started = Instant::now();
        let max_steps = request
            .max_steps
            .unwrap_or(MAX_BROWSER_RUN_STEPS)
            .clamp(1, MAX_BROWSER_RUN_STEPS);
        if request.steps.is_empty() {
            return Err(BotBrowserError::ScriptValidation(
                "browser_run requires at least 1 step".to_string(),
            ));
        }
        if request.steps.len() > max_steps {
            return Err(BotBrowserError::ScriptValidation(format!(
                "browser_run step count {} exceeds max_steps limit ({max_steps})",
                request.steps.len()
            )));
        }

        let total_steps = request.steps.len();
        let last_obs_seq = initial_backend
            .host_observer_events_since(0, 1)
            .last()
            .map_or(0, |e| e.seq);
        let initial_cef_tab = initial_backend.cef_surface_target().map(|(_, tid)| tid);
        let space_name = request
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
            .to_string();
        let initial_tab_id = request
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| initial_cef_tab.map(|t| format!("cef-tab-{t}")))
            .unwrap_or_else(|| "t1".to_string());
        let initial_url = initial_backend.current_url().await.unwrap_or_default();
        let initial_title = initial_backend.page_title().await.unwrap_or_default();

        let mut tab_registry = RunTabRegistry::new(
            initial_tab_id.clone(),
            initial_cef_tab,
            initial_url.clone(),
            initial_title.clone(),
        );
        if let Some(th) = tab_host {
            tab_registry.sync_from_host_tabs(th.list_tabs().await);
        }
        if let Some((ref host, cur_tid)) = initial_backend.cef_surface_target() {
            tab_registry.sync_from_cef_host(host, Some(cur_tid));
        }

        let mut tracker = RoundStatusTracker::from_single_page(
            DEFAULT_SPACE_ID,
            space_name.clone(),
            "p1",
            if initial_title.is_empty() {
                initial_url.clone()
            } else {
                initial_title.clone()
            },
            initial_tab_id,
        );
        sync_registry_into_tracker(&tab_registry, &mut tracker);

        let mut state = RunExecutionState {
            quarantine: HardStopQuarantine::new(),
            variables: BTreeMap::new(),
            completed_steps: 0,
            total_executed_steps: 0,
            last_snapshot: None,
            last_screenshot_b64: None,
            last_obs_seq,
            trace: request.record_trace.then(|| {
                BrowserActionTrace::new(
                    request
                        .session_id
                        .as_deref()
                        .unwrap_or("browser_run_session"),
                )
            }),
            tracker,
            tab_registry,
            active_backend_override: None,
            fatal_error: None,
        };

        execute_step_slice(
            initial_backend,
            tab_host,
            guard,
            &request.steps,
            0,
            &mut state,
        )
        .await?;

        let duration_ms = started.elapsed().as_millis() as u64;
        match state.quarantine.into_output() {
            QuarantineOutput::HardStopped(hs) => Ok(BrowserRunResult {
                ok: false,
                completed_steps: state.completed_steps,
                total_steps,
                duration_ms,
                hard_stop: Some(hs),
                receipts: Vec::new(),
                logs: Vec::new(),
                variables: BTreeMap::new(),
                final_snapshot: None,
                final_screenshot_png_base64: None,
                recorded_trace: None,
                round_status_line: None,
                active_tab_id: None,
                error: None,
            }),
            QuarantineOutput::Completed { mut logs, receipts } => {
                let active_override = state.active_backend_override.clone();
                let active_backend: &dyn BrowserSessionBackend = active_override
                    .as_deref()
                    .unwrap_or(initial_backend);

                if state.fatal_error.is_none() {
                    if let Some(ref opts) = request.final_snapshot {
                        match active_backend.snapshot_dom_with_options(opts).await {
                            Ok(snap) => {
                                state.last_snapshot = Some(snap);
                            }
                            Err(snap_err) => {
                                logs.push(format!("final_snapshot warning: {snap_err}"));
                            }
                        }
                    }
                }
                if let Some(ref mut tr) = state.trace {
                    tr.mark_completed();
                }

                // Refresh active page metadata and all accessible tabs before emitting summary line.
                let final_url = state
                    .last_snapshot
                    .as_ref()
                    .map(|s| s.url.clone())
                    .filter(|u| !u.is_empty())
                    .or_else(|| None);
                let resolved_url = match final_url {
                    Some(u) => Some(u),
                    None => active_backend.current_url().await.ok(),
                };
                let final_title = state
                    .last_snapshot
                    .as_ref()
                    .map(|s| s.title.clone())
                    .filter(|t| !t.is_empty());
                let resolved_title = match final_title {
                    Some(t) => Some(t),
                    None => active_backend.page_title().await.ok(),
                };
                state
                    .tab_registry
                    .update_active_metadata(resolved_url.as_deref(), resolved_title.as_deref());
                if let Some(th) = tab_host {
                    state.tab_registry.sync_from_host_tabs(th.list_tabs().await);
                }
                if let Some((ref host, cur_tid)) = active_backend.cef_surface_target() {
                    state.tab_registry.sync_from_cef_host(host, Some(cur_tid));
                }
                sync_registry_into_tracker(&state.tab_registry, &mut state.tracker);

                let formatted = state.tracker.format_consuming_notices();
                let round_status_line =
                    (!formatted.line.is_empty()).then_some(formatted.line);

                Ok(BrowserRunResult {
                    ok: state.fatal_error.is_none(),
                    completed_steps: state.completed_steps,
                    total_steps,
                    duration_ms,
                    hard_stop: None,
                    receipts,
                    logs,
                    variables: state.variables,
                    final_snapshot: state.last_snapshot,
                    final_screenshot_png_base64: state.last_screenshot_b64,
                    recorded_trace: if state.fatal_error.is_none() {
                        state.trace
                    } else {
                        None
                    },
                    round_status_line,
                    active_tab_id: Some(state.tab_registry.active_tab_id.clone()),
                    error: state.fatal_error,
                })
            }
        }
    }
}

fn sync_registry_into_tracker(tab_registry: &RunTabRegistry, tracker: &mut RoundStatusTracker) {
    for entry in &tab_registry.tabs {
        tracker.add_page(
            DEFAULT_SPACE_ID,
            RoundStatusPage {
                label: entry.label.clone(),
                title: if entry.title.is_empty() {
                    entry.url.clone()
                } else {
                    entry.title.clone()
                },
                target_id: entry.tab_id.clone(),
                opened_by: entry.opened_by,
                created_in_task: true,
            },
        );
    }
}

fn execute_step_slice<'a>(
    initial_backend: &'a dyn BrowserSessionBackend,
    tab_host: Option<&'a dyn BrowserRunTabHost>,
    guard: &'a dyn BrowserRunGuard,
    steps: &'a [BrowserRunStep],
    depth: usize,
    state: &'a mut RunExecutionState,
) -> Pin<Box<dyn Future<Output = Result<(), BotBrowserError>> + Send + 'a>> {
    Box::pin(async move {
        if depth > MAX_CONTROL_FLOW_DEPTH {
            state.fatal_error = Some(format!(
                "browser_run control-flow nesting depth exceeded limit ({MAX_CONTROL_FLOW_DEPTH})"
            ));
            return Ok(());
        }

        for step in steps {
            if state.quarantine.is_hard_stopped() || state.fatal_error.is_some() {
                break;
            }
            let step_index = state.total_executed_steps;
            if step_index >= MAX_TOTAL_EXPANDED_STEPS {
                state.fatal_error = Some(format!(
                    "browser_run expanded step count exceeded safety limit ({MAX_TOTAL_EXPANDED_STEPS})"
                ));
                break;
            }
            state.total_executed_steps += 1;

            let active_override = state.active_backend_override.clone();
            let cur_backend: &dyn BrowserSessionBackend = active_override
                .as_deref()
                .unwrap_or(initial_backend);

            let step_name = step.action.action_name();
            let is_mutating = step.action.is_mutating();
            let is_navigation = step.action.is_navigation();
            let status_label = step
                .label
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| step.action.default_status_label());

            // 1. Pre-step security & takeover guard (always evaluated on fully interpolated step
            //    so templated `{{url}}` / `{{selector}}` / `{{file}}` can never bypass origin policy,
            //    SSRF validation, sensitive-locator checks, or domain approval).
            let resolved_step = interpolate_step(step, &state.variables);
            match guard
                .before_step(step_index, &resolved_step, is_mutating)
                .await?
            {
                GuardDecision::Allow => {}
                GuardDecision::HardStop(hs) => {
                    state.quarantine.mark_hard_stop(hs);
                    break;
                }
            }

            // 2. Conditional `if_visible` check — only skip on `LocatorNotFound`; fatal errors propagate.
            if let Some(ref cond_locator) = step.if_visible {
                let resolved_cond = interpolate_locator(cond_locator, &state.variables);
                match cur_backend.wait_for_locator(&resolved_cond, 150).await {
                    Ok(_) => {}
                    Err(BotBrowserError::LocatorNotFound(_)) => {
                        state.quarantine.push_log(format!(
                            "step[{step_index}] {step_name}: skipped (if_visible not present)"
                        ));
                        state.quarantine.push_receipt(ActionReceipt {
                            step_index,
                            action: step_name.to_string(),
                            ok: true,
                            duration_ms: 0,
                            url: cur_backend.current_url().await.ok(),
                            detail: Some("skipped_if_visible".to_string()),
                            saved_var: None,
                            value: None,
                            popups: Vec::new(),
                            dialog: cur_backend.active_js_dialog().map(|d| d.summary()),
                            transient_events: Vec::new(),
                        });
                        if depth == 0 {
                            state.completed_steps += 1;
                        }
                        continue;
                    }
                    Err(err) => {
                        if let Some(hs) = error_to_hard_stop(&err, step_index, step_name) {
                            state.quarantine.mark_hard_stop(hs);
                            break;
                        }
                        let msg = err.to_string();
                        state.quarantine.push_log(format!(
                            "step[{step_index}] {step_name}: if_visible fatal error: {msg}"
                        ));
                        state.quarantine.push_receipt(ActionReceipt {
                            step_index,
                            action: step_name.to_string(),
                            ok: false,
                            duration_ms: 0,
                            url: cur_backend.current_url().await.ok(),
                            detail: Some(msg.clone()),
                            saved_var: None,
                            value: None,
                            popups: Vec::new(),
                            dialog: cur_backend.active_js_dialog().map(|d| d.summary()),
                            transient_events: Vec::new(),
                        });
                        state.fatal_error = Some(msg);
                        break;
                    }
                }
            }

            // 3. Control-flow blocks (`ForEach` / `IfVar`).
            match &step.action {
                BrowserRunStepAction::ForEach {
                    items_var,
                    item_var,
                    index_var,
                    max_iterations,
                    steps: body_steps,
                } => {
                    let cap = max_iterations
                        .unwrap_or(MAX_FOR_EACH_ITERATIONS)
                        .min(MAX_FOR_EACH_ITERATIONS);
                    let items = match resolve_var_path(&state.variables, items_var) {
                        Some(Value::Array(arr)) => arr.clone(),
                        Some(other) => {
                            let msg = format!(
                                "for_each variable '{items_var}' must be a JSON array, got {other}"
                            );
                            state.fatal_error = Some(msg);
                            break;
                        }
                        None => {
                            let msg = format!(
                                "for_each variable '{items_var}' was not set by an earlier step"
                            );
                            state.fatal_error = Some(msg);
                            break;
                        }
                    };
                    let iter_count = items.len().min(cap);
                    let prev_item = state.variables.get(item_var).cloned();
                    let prev_idx = index_var
                        .as_deref()
                        .and_then(|k| state.variables.get(k).cloned());

                    for (idx, item_val) in items.into_iter().take(iter_count).enumerate() {
                        if state.quarantine.is_hard_stopped() || state.fatal_error.is_some() {
                            break;
                        }
                        state.variables.insert(item_var.clone(), item_val);
                        if let Some(idx_key) = index_var {
                            state.variables.insert(idx_key.clone(), json!(idx));
                        }
                        execute_step_slice(
                            initial_backend,
                            tab_host,
                            guard,
                            body_steps,
                            depth + 1,
                            state,
                        )
                        .await?;
                    }

                    match prev_item {
                        Some(v) => {
                            state.variables.insert(item_var.clone(), v);
                        }
                        None => {
                            state.variables.remove(item_var);
                        }
                    }
                    if let Some(idx_key) = index_var {
                        match prev_idx {
                            Some(v) => {
                                state.variables.insert(idx_key.clone(), v);
                            }
                            None => {
                                state.variables.remove(idx_key);
                            }
                        }
                    }

                    if !state.quarantine.is_hard_stopped() && state.fatal_error.is_none() {
                        let post_override = state.active_backend_override.clone();
                        let post_backend: &dyn BrowserSessionBackend = post_override
                            .as_deref()
                            .unwrap_or(initial_backend);
                        state.quarantine.push_log(format!(
                            "step[{step_index}] for_each({items_var}): ran {iter_count} iteration(s)"
                        ));
                        state.quarantine.push_receipt(ActionReceipt {
                            step_index,
                            action: "for_each".to_string(),
                            ok: true,
                            duration_ms: 0,
                            url: post_backend.current_url().await.ok(),
                            detail: Some(format!("iterations={iter_count}")),
                            saved_var: None,
                            value: Some(json!({ "iterations": iter_count })),
                            popups: Vec::new(),
                            dialog: post_backend.active_js_dialog().map(|d| d.summary()),
                            transient_events: Vec::new(),
                        });
                        if depth == 0 {
                            state.completed_steps += 1;
                        }
                    }
                    continue;
                }
                BrowserRunStepAction::IfVar {
                    var,
                    equals,
                    contains,
                    negate,
                    then_steps,
                    else_steps,
                } => {
                    let matched = evaluate_if_var_condition(
                        &state.variables,
                        var,
                        equals.as_ref(),
                        contains.as_deref(),
                        *negate,
                    );
                    let branch = if matched { then_steps } else { else_steps };
                    if !branch.is_empty() {
                        execute_step_slice(
                            initial_backend,
                            tab_host,
                            guard,
                            branch,
                            depth + 1,
                            state,
                        )
                        .await?;
                    }
                    if !state.quarantine.is_hard_stopped() && state.fatal_error.is_none() {
                        let post_override = state.active_backend_override.clone();
                        let post_backend: &dyn BrowserSessionBackend = post_override
                            .as_deref()
                            .unwrap_or(initial_backend);
                        let branch_name = if matched { "then" } else { "else" };
                        state.quarantine.push_log(format!(
                            "step[{step_index}] if_var({var}): took {branch_name} branch"
                        ));
                        state.quarantine.push_receipt(ActionReceipt {
                            step_index,
                            action: "if_var".to_string(),
                            ok: true,
                            duration_ms: 0,
                            url: post_backend.current_url().await.ok(),
                            detail: Some(format!("branch={branch_name}")),
                            saved_var: None,
                            value: Some(json!({ "matched": matched, "branch": branch_name })),
                            popups: Vec::new(),
                            dialog: post_backend.active_js_dialog().map(|d| d.summary()),
                            transient_events: Vec::new(),
                        });
                        if depth == 0 {
                            state.completed_steps += 1;
                        }
                    }
                    continue;
                }
                _ => {}
            }

            let url_before = cur_backend.current_url().await.ok();
            guard
                .on_action_status(step_index, &status_label, None, None)
                .await;

            // 4. Execute atomic step (with optional RetryOnce on retryable failures).
            let max_attempts = match step.on_error {
                BrowserRunStepErrorPolicy::RetryOnce => 2,
                BrowserRunStepErrorPolicy::Abort | BrowserRunStepErrorPolicy::Continue => 1,
            };
            let mut attempt = 0usize;
            let step_outcome = loop {
                attempt += 1;
                let res = execute_single_step(
                    cur_backend,
                    tab_host,
                    guard,
                    step_index,
                    step,
                    &state.variables,
                    &mut state.last_obs_seq,
                    &mut state.tracker,
                    &mut state.tab_registry,
                    DEFAULT_SPACE_ID,
                )
                .await;
                match res {
                    Ok(exec) => break Ok(exec),
                    Err(err) => {
                        if let Some(hs) = error_to_hard_stop(&err, step_index, step_name) {
                            state.quarantine.mark_hard_stop(hs);
                            break Err(err);
                        }
                        let retryable = !matches!(
                            err,
                            BotBrowserError::OriginDenied { .. }
                                | BotBrowserError::PermissionDenied(_)
                                | BotBrowserError::ApprovalDenied(_)
                                | BotBrowserError::StaleRef { .. }
                                | BotBrowserError::ControlCancelled(_)
                                | BotBrowserError::DialogBlocked { .. }
                        );
                        if attempt < max_attempts && retryable {
                            tokio::time::sleep(Duration::from_millis(120)).await;
                            continue;
                        }
                        break Err(err);
                    }
                }
            };

            if state.quarantine.is_hard_stopped() {
                break;
            }

            match step_outcome {
                Ok(mut exec) => {
                    if let Some((new_label, new_tab_id, new_backend)) = exec.switched_backend.take()
                    {
                        state.tab_registry.active_label = new_label;
                        state.tab_registry.active_tab_id = new_tab_id.clone();
                        state
                            .tracker
                            .mark_page_observed(DEFAULT_SPACE_ID, &new_tab_id);
                        state.last_obs_seq = new_backend
                            .host_observer_events_since(0, 1)
                            .last()
                            .map_or(0, |e| e.seq);
                        state.active_backend_override = Some(new_backend);
                    }
                    if let Some(ref var_name) = step.save_as {
                        if let Some(ref val) = exec.receipt.value {
                            state.variables.insert(var_name.clone(), val.clone());
                            exec.receipt.saved_var = Some(var_name.clone());
                        }
                    }
                    if let Some(snap) = exec.snapshot {
                        state.last_snapshot = Some(snap);
                    }
                    if let Some(b64) = exec.screenshot_b64 {
                        state.last_screenshot_b64 = Some(b64);
                    }
                    if exec.cursor_x.is_some() || exec.cursor_y.is_some() {
                        guard
                            .on_action_status(
                                step_index,
                                &status_label,
                                exec.cursor_x,
                                exec.cursor_y,
                            )
                            .await;
                    }
                    if let (Some(tr), Some(recorded)) = (state.trace.as_mut(), exec.recorded_action)
                    {
                        if tr.initial_url.is_none() {
                            tr.initial_url = exec.receipt.url.clone();
                        }
                        tr.push_action(
                            exec.receipt.url.clone(),
                            recorded,
                            Some(exec.receipt.duration_ms),
                        );
                    }

                    let url_changed = match (url_before.as_deref(), exec.receipt.url.as_deref()) {
                        (Some(before), Some(after)) => {
                            !before.is_empty() && !after.is_empty() && before != after
                        }
                        _ => false,
                    };
                    let effective_is_navigation = is_navigation || url_changed;

                    // 5. Post-step security & takeover guard.
                    match guard
                        .after_step(
                            step_index,
                            &resolved_step,
                            effective_is_navigation,
                            is_mutating,
                            &exec.receipt,
                        )
                        .await?
                    {
                        GuardDecision::Allow => {}
                        GuardDecision::HardStop(hs) => {
                            state.quarantine.mark_hard_stop(hs);
                            break;
                        }
                    }

                    state.quarantine.push_log(format!(
                        "step[{step_index}] {step_name}: ok ({}ms)",
                        exec.receipt.duration_ms
                    ));
                    state.quarantine.push_receipt(exec.receipt);
                    if depth == 0 {
                        state.completed_steps += 1;
                    }
                }
                Err(err) => {
                    let msg = err.to_string();
                    let cur_url = cur_backend.current_url().await.ok();
                    let dialog = cur_backend.active_js_dialog().map(|d| d.summary());
                    state
                        .quarantine
                        .push_log(format!("step[{step_index}] {step_name}: error: {msg}"));
                    state.quarantine.push_receipt(ActionReceipt {
                        step_index,
                        action: step_name.to_string(),
                        ok: false,
                        duration_ms: 0,
                        url: cur_url,
                        detail: Some(msg.clone()),
                        saved_var: None,
                        value: None,
                        popups: Vec::new(),
                        dialog,
                        transient_events: Vec::new(),
                    });
                    if matches!(step.on_error, BrowserRunStepErrorPolicy::Continue)
                        && !matches!(
                            err,
                            BotBrowserError::OriginDenied { .. }
                                | BotBrowserError::PermissionDenied(_)
                                | BotBrowserError::ControlCancelled(_)
                                | BotBrowserError::DialogBlocked { .. }
                        )
                    {
                        continue;
                    }
                    state.fatal_error = Some(msg);
                    break;
                }
            }
        }
        Ok(())
    })
}

fn error_to_hard_stop(
    err: &BotBrowserError,
    step_index: usize,
    step_name: &str,
) -> Option<HardStopReceipt> {
    match err {
        BotBrowserError::OriginApprovalRequired {
            origin,
            host,
            is_loopback,
            display_warning,
        } => {
            let reason = TakeoverReason::DomainApproval {
                origin: origin.clone(),
                host: host.clone(),
                is_loopback: *is_loopback,
                display_warning: display_warning.clone(),
            };
            Some(HardStopReceipt {
                code: reason.code().to_string(),
                reason: HardStopKind::Takeover(reason),
                step_index,
                step_name: step_name.to_string(),
                guidance: format!(
                    "Domain approval required for {origin} ({host}). Ask the user to approve this origin before continuing."
                ),
                current_url: Some(origin.clone()),
            })
        }
        BotBrowserError::ControlCancelled(msg) => Some(HardStopReceipt {
            code: "USER_CONTROL_ACTIVE".to_string(),
            reason: HardStopKind::UserControl {
                origin: String::new(),
                reason: msg.clone(),
            },
            step_index,
            step_name: step_name.to_string(),
            guidance: format!(
                "Browser automation stopped because user took control: {msg}. Wait for user handback before resuming."
            ),
            current_url: None,
        }),
        BotBrowserError::DialogBlocked {
            dialog_type,
            message,
        } => Some(HardStopReceipt {
            code: "DIALOG_BLOCKED".to_string(),
            reason: HardStopKind::DialogBlocked {
                origin: String::new(),
                dialog_type: dialog_type.clone(),
                message: message.clone(),
            },
            step_index,
            step_name: step_name.to_string(),
            guidance: format!(
                "A JavaScript {dialog_type} dialog ('{message}') is blocking the page. Handle it with handle_dialog before continuing."
            ),
            current_url: None,
        }),
        _ => None,
    }
}
