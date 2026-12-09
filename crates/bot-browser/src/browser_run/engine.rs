//! Execution engine for multi-step [`super::BrowserRunRequest`] workflows.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};

use super::{
    ActionReceipt, BrowserRunGuard, BrowserRunRequest, BrowserRunResult, BrowserRunStep,
    BrowserRunStepAction, BrowserRunStepErrorPolicy, GuardDecision, HardStopKind,
    HardStopQuarantine, HardStopReceipt, MAX_BROWSER_RUN_STEPS, QuarantineOutput,
};
use crate::backend::BrowserSessionBackend;
use crate::script_app::{BrowserActionTrace, RecordedActionKind};
use crate::types::{BotBrowserError, BrowserSnapshot, SemanticLocator, TakeoverReason};

const DEFAULT_WAIT_TIMEOUT_MS: u64 = 8_000;
const DEFAULT_NETWORK_IDLE_MS: u64 = 500;

/// Executes sandboxed, policy-checked multi-step [`BrowserRunRequest`] workflows.
pub struct BrowserRunEngine;

impl BrowserRunEngine {
    pub async fn execute(
        backend: &dyn BrowserSessionBackend,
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
        let mut quarantine = HardStopQuarantine::new();
        let mut variables: BTreeMap<String, Value> = BTreeMap::new();
        let mut completed_steps = 0usize;
        let mut last_snapshot: Option<BrowserSnapshot> = None;
        let mut last_screenshot_b64: Option<String> = None;
        let mut last_obs_seq: u64 = backend
            .host_observer_events_since(0, 1)
            .last()
            .map_or(0, |e| e.seq);
        let mut trace = request.record_trace.then(|| {
            BrowserActionTrace::new(
                request
                    .session_id
                    .as_deref()
                    .unwrap_or("browser_run_session"),
            )
        });
        let mut fatal_error: Option<String> = None;

        for (step_index, step) in request.steps.iter().enumerate() {
            let step_name = step.action.action_name();
            let is_mutating = step.action.is_mutating();
            let is_navigation = step.action.is_navigation();
            let status_label = step
                .label
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| step.action.default_status_label());

            // 1. Pre-step security & takeover guard.
            match guard.before_step(step_index, step, is_mutating).await? {
                GuardDecision::Allow => {}
                GuardDecision::HardStop(hs) => {
                    quarantine.mark_hard_stop(hs);
                    break;
                }
            }

            // 2. Conditional `if_visible` check — only skip on `LocatorNotFound`; fatal errors
            //    (`ControlCancelled`, `StaleRef`, `OriginDenied`, transport disconnect) MUST propagate!
            if let Some(ref cond_locator) = step.if_visible {
                match backend.wait_for_locator(cond_locator, 150).await {
                    Ok(_) => {}
                    Err(BotBrowserError::LocatorNotFound(_)) => {
                        quarantine.push_log(format!(
                            "step[{step_index}] {step_name}: skipped (if_visible not present)"
                        ));
                        quarantine.push_receipt(ActionReceipt {
                            step_index,
                            action: step_name.to_string(),
                            ok: true,
                            duration_ms: 0,
                            url: backend.current_url().await.ok(),
                            detail: Some("skipped_if_visible".to_string()),
                            saved_var: None,
                            value: None,
                            popups: Vec::new(),
                            dialog: None,
                            transient_events: Vec::new(),
                        });
                        completed_steps += 1;
                        continue;
                    }
                    Err(err) => {
                        if let Some(hs) = error_to_hard_stop(&err, step_index, step_name) {
                            quarantine.mark_hard_stop(hs);
                            break;
                        }
                        let msg = err.to_string();
                        quarantine.push_log(format!(
                            "step[{step_index}] {step_name}: if_visible fatal error: {msg}"
                        ));
                        quarantine.push_receipt(ActionReceipt {
                            step_index,
                            action: step_name.to_string(),
                            ok: false,
                            duration_ms: 0,
                            url: backend.current_url().await.ok(),
                            detail: Some(msg.clone()),
                            saved_var: None,
                            value: None,
                            popups: Vec::new(),
                            dialog: None,
                            transient_events: Vec::new(),
                        });
                        fatal_error = Some(msg);
                        break;
                    }
                }
            }

            let url_before = backend.current_url().await.ok();
            guard.on_action_status(step_index, &status_label, None, None).await;

            // 3. Execute step (with optional RetryOnce on retryable failures).
            let max_attempts = match step.on_error {
                BrowserRunStepErrorPolicy::RetryOnce => 2,
                BrowserRunStepErrorPolicy::Abort | BrowserRunStepErrorPolicy::Continue => 1,
            };
            let mut attempt = 0usize;
            let step_outcome = loop {
                attempt += 1;
                let res = execute_single_step(
                    backend,
                    guard,
                    step_index,
                    step,
                    &variables,
                    &mut last_obs_seq,
                )
                .await;
                match res {
                    Ok(exec) => break Ok(exec),
                    Err(err) => {
                        if let Some(hs) = error_to_hard_stop(&err, step_index, step_name) {
                            quarantine.mark_hard_stop(hs);
                            break Err(err);
                        }
                        let retryable = !matches!(
                            err,
                            BotBrowserError::OriginDenied { .. }
                                | BotBrowserError::PermissionDenied(_)
                                | BotBrowserError::ApprovalDenied(_)
                                | BotBrowserError::StaleRef { .. }
                                | BotBrowserError::ControlCancelled(_)
                        );
                        if attempt < max_attempts && retryable {
                            tokio::time::sleep(Duration::from_millis(120)).await;
                            continue;
                        }
                        break Err(err);
                    }
                }
            };

            if quarantine.is_hard_stopped() {
                break;
            }

            match step_outcome {
                Ok(mut exec) => {
                    if let Some(ref var_name) = step.save_as {
                        if let Some(ref val) = exec.receipt.value {
                            variables.insert(var_name.clone(), val.clone());
                            exec.receipt.saved_var = Some(var_name.clone());
                        }
                    }
                    if let Some(snap) = exec.snapshot {
                        last_snapshot = Some(snap);
                    }
                    if let Some(b64) = exec.screenshot_b64 {
                        last_screenshot_b64 = Some(b64);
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
                    if let (Some(tr), Some(recorded)) = (trace.as_mut(), exec.recorded_action) {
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

                    // 4. Post-step security & takeover guard.
                    match guard
                        .after_step(
                            step_index,
                            step,
                            effective_is_navigation,
                            is_mutating,
                            &exec.receipt,
                        )
                        .await?
                    {
                        GuardDecision::Allow => {}
                        GuardDecision::HardStop(hs) => {
                            quarantine.mark_hard_stop(hs);
                            break;
                        }
                    }

                    quarantine.push_log(format!(
                        "step[{step_index}] {step_name}: ok ({}ms)",
                        exec.receipt.duration_ms
                    ));
                    quarantine.push_receipt(exec.receipt);
                    completed_steps += 1;
                }
                Err(err) => {
                    let msg = err.to_string();
                    let cur_url = backend.current_url().await.ok();
                    quarantine.push_log(format!("step[{step_index}] {step_name}: error: {msg}"));
                    quarantine.push_receipt(ActionReceipt {
                        step_index,
                        action: step_name.to_string(),
                        ok: false,
                        duration_ms: 0,
                        url: cur_url,
                        detail: Some(msg.clone()),
                        saved_var: None,
                        value: None,
                        popups: Vec::new(),
                        dialog: None,
                        transient_events: Vec::new(),
                    });
                    if matches!(step.on_error, BrowserRunStepErrorPolicy::Continue)
                        && !matches!(
                            err,
                            BotBrowserError::OriginDenied { .. }
                                | BotBrowserError::PermissionDenied(_)
                                | BotBrowserError::ControlCancelled(_)
                        )
                    {
                        continue;
                    }
                    fatal_error = Some(msg);
                    break;
                }
            }
        }

        let duration_ms = started.elapsed().as_millis() as u64;
        match quarantine.into_output() {
            QuarantineOutput::HardStopped(hs) => Ok(BrowserRunResult {
                ok: false,
                completed_steps,
                total_steps,
                duration_ms,
                hard_stop: Some(hs),
                receipts: Vec::new(),
                logs: Vec::new(),
                variables: BTreeMap::new(),
                final_snapshot: None,
                final_screenshot_png_base64: None,
                recorded_trace: None,
                error: None,
            }),
            QuarantineOutput::Completed { mut logs, receipts } => {
                if fatal_error.is_none() {
                    if let Some(ref opts) = request.final_snapshot {
                        match backend.snapshot_dom_with_options(opts).await {
                            Ok(snap) => {
                                last_snapshot = Some(snap);
                            }
                            Err(snap_err) => {
                                logs.push(format!("final_snapshot warning: {snap_err}"));
                            }
                        }
                    }
                }
                if let Some(ref mut tr) = trace {
                    tr.mark_completed();
                }
                Ok(BrowserRunResult {
                    ok: fatal_error.is_none(),
                    completed_steps,
                    total_steps,
                    duration_ms,
                    hard_stop: None,
                    receipts,
                    logs,
                    variables,
                    final_snapshot: last_snapshot,
                    final_screenshot_png_base64: last_screenshot_b64,
                    recorded_trace: if fatal_error.is_none() { trace } else { None },
                    error: fatal_error,
                })
            }
        }
    }
}

struct StepExecutionOutput {
    receipt: ActionReceipt,
    cursor_x: Option<f64>,
    cursor_y: Option<f64>,
    snapshot: Option<BrowserSnapshot>,
    screenshot_b64: Option<String>,
    recorded_action: Option<RecordedActionKind>,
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
        _ => None,
    }
}

fn interpolate_vars(template: &str, vars: &BTreeMap<String, Value>) -> String {
    if vars.is_empty() || !template.contains("{{") {
        return template.to_string();
    }
    let mut out = template.to_string();
    for (k, v) in vars {
        let needle = format!("{{{{{k}}}}}");
        if out.contains(&needle) {
            let repl = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            out = out.replace(&needle, &repl);
        }
    }
    out
}

async fn execute_single_step(
    backend: &dyn BrowserSessionBackend,
    guard: &dyn BrowserRunGuard,
    step_index: usize,
    step: &BrowserRunStep,
    vars: &BTreeMap<String, Value>,
    last_obs_seq: &mut u64,
) -> Result<StepExecutionOutput, BotBrowserError> {
    let started = Instant::now();
    let action_name = step.action.action_name().to_string();
    let mut cursor_x = None;
    let mut cursor_y = None;
    let mut detail = None;
    let mut value: Option<Value> = None;
    let mut url: Option<String> = None;
    let mut snapshot: Option<BrowserSnapshot> = None;
    let mut screenshot_b64: Option<String> = None;
    let mut recorded_action: Option<RecordedActionKind> = None;

    match &step.action {
        BrowserRunStepAction::Navigate { url: target } => {
            let resolved_url = interpolate_vars(target, vars);
            let nav = backend.navigate(&resolved_url).await?;
            url = Some(nav.url.clone());
            value = Some(json!({ "url": nav.url, "title": nav.title, "origin": nav.origin }));
            recorded_action = Some(RecordedActionKind::Navigate { url: resolved_url });
        }
        BrowserRunStepAction::Fill {
            locator,
            value: raw_val,
            is_secret,
        } => {
            let fill_val = if *is_secret {
                raw_val.clone()
            } else {
                interpolate_vars(raw_val, vars)
            };
            let out = backend.fill_locator(locator, &fill_val, *is_secret).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.clone();
            recorded_action = Some(RecordedActionKind::Fill {
                locator: locator.clone(),
                value: if *is_secret {
                    "[REDACTED]".to_string()
                } else {
                    fill_val
                },
                is_secret: *is_secret,
                vault_key_hint: None,
                parameter_name_hint: None,
            });
        }
        BrowserRunStepAction::Click { locator } => {
            let out = backend.click_locator(locator).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.clone();
            recorded_action = Some(RecordedActionKind::Click {
                locator: locator.clone(),
            });
        }
        BrowserRunStepAction::Hover { locator } => {
            let out = backend.hover_locator(locator).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.clone();
        }
        BrowserRunStepAction::Drag {
            source,
            target,
            from_x,
            from_y,
            to_x,
            to_y,
        } => {
            let out = match (source, target) {
                (Some(s), Some(t)) => backend.drag_locator(s, t).await?,
                _ => match (from_x, from_y, to_x, to_y) {
                    (Some(fx), Some(fy), Some(tx), Some(ty)) => {
                        backend.drag_coords(*fx, *fy, *tx, *ty).await?
                    }
                    _ => {
                        return Err(BotBrowserError::ScriptValidation(
                            "drag step requires either (source, target) locators or (from_x, from_y, to_x, to_y)"
                                .to_string(),
                        ));
                    }
                },
            };
            cursor_x = out.x;
            cursor_y = out.y;
        }
        BrowserRunStepAction::SelectOption {
            locator,
            label,
            value: opt_val,
            index,
        } => {
            let out = backend
                .select_option_locator(locator, label.as_deref(), opt_val.as_deref(), *index)
                .await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector;
        }
        BrowserRunStepAction::PressKey {
            key,
            locator,
            modifiers,
        } => {
            let mod_mask = crate::backend::parse_modifier_names(modifiers)?;
            let spec = crate::backend::resolve_key_chord(key, mod_mask)?;
            let pre_baseline = if spec.is_enter
                && backend.backend_kind() != crate::types::BrowserBackendKind::MockCdp
            {
                Some(crate::observer::capture_pre_action_baseline(backend).await)
            } else {
                None
            };
            let out = backend
                .press_key_with_options(key, locator.as_ref(), mod_mask)
                .await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.or(out.extracted_text);
            if let Some(ref baseline) = pre_baseline {
                let _ = crate::observer::adaptive_post_action_probe_with_baseline(
                    backend,
                    baseline,
                    50,
                    250,
                    800,
                )
                .await;
            }
            let recorded_key = crate::backend::format_key_chord_with_modifiers(&spec);
            recorded_action = Some(RecordedActionKind::PressKey { key: recorded_key });
        }
        BrowserRunStepAction::Scroll {
            delta_x,
            delta_y,
            locator,
        } => {
            if let Some(loc) = locator {
                let out = backend.scroll_target_into_view_or_container(loc).await?;
                cursor_x = out.x;
                cursor_y = out.y;
            } else {
                let _ = backend.scroll(*delta_x, *delta_y).await?;
                recorded_action = Some(RecordedActionKind::Scroll {
                    delta_x: *delta_x,
                    delta_y: *delta_y,
                });
            }
        }
        BrowserRunStepAction::PasteRich {
            locator,
            text,
            html,
        } => {
            let resolved_text = interpolate_vars(text, vars);
            let resolved_html = html.as_deref().map(|h| interpolate_vars(h, vars));
            let out = backend
                .paste_rich_text(locator, &resolved_text, resolved_html.as_deref())
                .await?;
            cursor_x = out.x;
            cursor_y = out.y;
        }
        BrowserRunStepAction::HandleDialog {
            accept,
            prompt_text,
        } => {
            let resolved_prompt = prompt_text.as_deref().map(|p| interpolate_vars(p, vars));
            let _ = backend
                .handle_js_dialog(*accept, resolved_prompt.as_deref())
                .await?;
        }
        BrowserRunStepAction::WaitForSelector {
            locator,
            timeout_ms,
        } => {
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).min(30_000);
            let out = backend.wait_for_locator(locator, t).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            recorded_action = Some(RecordedActionKind::WaitFor {
                locator: locator.clone(),
                timeout_ms: t,
            });
        }
        BrowserRunStepAction::WaitForUrl {
            pattern,
            timeout_ms,
        } => {
            let want = interpolate_vars(pattern, vars);
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).min(30_000);
            let deadline = tokio::time::Instant::now() + Duration::from_millis(t.max(1));
            loop {
                if guard.is_cancelled().await {
                    return Err(BotBrowserError::ControlCancelled(format!(
                        "cancelled during wait_for_url at step {step_index}"
                    )));
                }
                let cur = backend.current_url().await.unwrap_or_default();
                if cur.contains(&want) {
                    url = Some(cur.clone());
                    value = Some(Value::String(cur));
                    break;
                }
                if tokio::time::Instant::now() >= deadline {
                    return Err(BotBrowserError::LocatorNotFound(format!(
                        "timed out after {t}ms waiting for URL matching '{want}' (last: '{cur}')"
                    )));
                }
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
        }
        BrowserRunStepAction::WaitForText { text, timeout_ms } => {
            let want = interpolate_vars(text, vars);
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).min(30_000);
            let loc = SemanticLocator::by_text(&want);
            let out = backend.wait_for_locator(&loc, t).await?;
            cursor_x = out.x;
            cursor_y = out.y;
        }
        BrowserRunStepAction::WaitForNetworkIdle {
            idle_ms,
            timeout_ms,
        } => {
            let idle = idle_ms.unwrap_or(DEFAULT_NETWORK_IDLE_MS).clamp(100, 10_000);
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).min(30_000);
            let deadline = tokio::time::Instant::now() + Duration::from_millis(t.max(1));
            let is_ws_real = backend
                .cdp_bridge()
                .is_some_and(|b| b.transport().is_real_browser_transport());
            let mut quiet_since: Option<Instant> = None;
            let mut poll_iter: u32 = 0;
            loop {
                if guard.is_cancelled().await {
                    return Err(BotBrowserError::ControlCancelled(format!(
                        "cancelled during wait_for_network_idle at step {step_index}"
                    )));
                }
                // On request-driven WebSocket CDP transports without a background reader loop,
                // issue a lightweight frame-tree probe every few ticks so queued `Network.*`
                // events (`requestWillBeSent` / `loadingFinished`) are drained into the tracker.
                if is_ws_real && poll_iter % 3 == 0 {
                    let _ = tokio::time::timeout(
                        Duration::from_millis(250),
                        backend.current_url(),
                    )
                    .await;
                }
                poll_iter = poll_iter.wrapping_add(1);
                let inflight = backend.inflight_network_count();
                if inflight == 0 {
                    let qs = *quiet_since.get_or_insert_with(Instant::now);
                    if qs.elapsed() >= Duration::from_millis(idle) {
                        detail = Some(format!("network_idle_{idle}ms"));
                        break;
                    }
                } else {
                    quiet_since = None;
                }
                if tokio::time::Instant::now() >= deadline {
                    return Err(BotBrowserError::Cdp(format!(
                        "timed out after {t}ms waiting for network idle ({inflight} requests still in flight)"
                    )));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        BrowserRunStepAction::ExtractText { locator } => {
            let text = backend.extract_text_locator(locator).await?;
            value = Some(Value::String(text));
            let key = step
                .save_as
                .clone()
                .unwrap_or_else(|| format!("extract_{step_index}"));
            recorded_action = Some(RecordedActionKind::ExtractText {
                locator: locator.clone(),
                output_key: key,
            });
        }
        BrowserRunStepAction::PageFetch {
            url: fetch_url,
            method,
            headers,
            body,
        } => {
            let resolved_url = interpolate_vars(fetch_url, vars);
            let resolved_body = body.as_deref().map(|b| interpolate_vars(b, vars));
            let resp = backend
                .page_fetch(
                    &resolved_url,
                    method.as_deref().unwrap_or("GET"),
                    headers,
                    resolved_body.as_deref(),
                )
                .await?;
            value = Some(serde_json::to_value(&resp).unwrap_or(Value::Null));
            detail = Some(format!("status={}", resp.status));
        }
        BrowserRunStepAction::AssertVisible { locator } => {
            let out = backend.wait_for_locator(locator, 1_500).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            recorded_action = Some(RecordedActionKind::AssertVisible {
                locator: locator.clone(),
            });
        }
        BrowserRunStepAction::AssertText {
            locator,
            expected,
            exact,
        } => {
            let want = interpolate_vars(expected, vars);
            let actual = backend.extract_text_locator(locator).await?;
            let matched = if *exact {
                actual.trim() == want.trim()
            } else {
                actual.contains(&want)
            };
            if !matched {
                return Err(BotBrowserError::ScriptReplay(format!(
                    "assert_text failed: expected '{}' (exact={exact}), got '{}'",
                    want, actual
                )));
            }
            value = Some(Value::String(actual));
            recorded_action = Some(RecordedActionKind::AssertTextContains {
                locator: locator.clone(),
                expected: want,
            });
        }
        BrowserRunStepAction::Snapshot { options } => {
            let snap = backend.snapshot_dom_with_options(options).await?;
            url = Some(snap.url.clone());
            detail = Some(format!(
                "rev={} elements={}",
                snap.snapshot_rev,
                snap.interactive_elements.len()
            ));
            snapshot = Some(snap);
        }
        BrowserRunStepAction::Screenshot { full_page } => {
            let png = if *full_page {
                if let Some(bridge) = backend.cdp_bridge() {
                    bridge.capture_screenshot_png(true).await?
                } else {
                    backend.capture_screenshot().await?
                }
            } else {
                backend.capture_screenshot().await?
            };
            let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
            detail = Some(format!("bytes={}", png.len()));
            screenshot_b64 = Some(b64);
        }
    }

    if url.is_none() {
        url = backend.current_url().await.ok();
    }
    let transient_events = backend.host_observer_events_since(*last_obs_seq, 8);
    if let Some(max_seq) = transient_events.iter().map(|e| e.seq).max() {
        *last_obs_seq = (*last_obs_seq).max(max_seq);
    }

    let duration_ms = started.elapsed().as_millis() as u64;
    Ok(StepExecutionOutput {
        receipt: ActionReceipt {
            step_index,
            action: action_name,
            ok: true,
            duration_ms,
            url,
            detail,
            saved_var: None,
            value,
            popups: Vec::new(),
            dialog: None,
            transient_events,
        },
        cursor_x,
        cursor_y,
        snapshot,
        screenshot_b64,
        recorded_action,
    })
}
