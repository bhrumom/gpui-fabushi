//! Atomic step execution, popup/dialog receipt enrichment, and template interpolation for
//! [`super::BrowserRunEngine`].

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};

use super::{ActionReceipt, BrowserRunGuard, BrowserRunStep, BrowserRunStepAction};
use crate::backend::{BrowserSessionBackend, validate_and_canonicalize_navigation_url};
use crate::page_ledger::PageOrigin;
use crate::round_status::{RoundStatusPage, RoundStatusTracker, UnhandledPageNotice};
use crate::script_app::RecordedActionKind;
use crate::types::{BotBrowserError, BrowserSnapshot, ClickOptions, PointerButton, SemanticLocator};

const DEFAULT_WAIT_TIMEOUT_MS: u64 = 8_000;
const DEFAULT_NETWORK_IDLE_MS: u64 = 500;

pub(crate) struct StepExecutionOutput {
    pub(crate) receipt: ActionReceipt,
    pub(crate) cursor_x: Option<f64>,
    pub(crate) cursor_y: Option<f64>,
    pub(crate) snapshot: Option<BrowserSnapshot>,
    pub(crate) screenshot_b64: Option<String>,
    pub(crate) recorded_action: Option<RecordedActionKind>,
}

#[derive(Debug, Default)]
pub(crate) struct RunTabRegistry {
    pub(crate) next_label_num: u64,
    pub(crate) tabs: Vec<(String, u64)>,
}

impl RunTabRegistry {
    pub(crate) fn new(initial_cef_tab: Option<u64>) -> Self {
        let mut tabs = Vec::new();
        if let Some(tid) = initial_cef_tab {
            tabs.push(("p1".to_string(), tid));
        }
        Self {
            next_label_num: 2,
            tabs,
        }
    }

    fn resolve(&self, label: Option<&str>, target_id: Option<&str>, index: Option<usize>) -> Option<(String, u64)> {
        if let Some(lbl) = label.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(found) = self.tabs.iter().find(|(l, _)| l == lbl) {
                return Some(found.clone());
            }
        }
        if let Some(tid_str) = target_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(tid) = tid_str.parse::<u64>() {
                let lbl = self
                    .tabs
                    .iter()
                    .find(|(_, id)| *id == tid)
                    .map(|(l, _)| l.clone())
                    .unwrap_or_else(|| tid_str.to_string());
                return Some((lbl, tid));
            }
        }
        if let Some(idx) = index {
            return self.tabs.get(idx).cloned();
        }
        None
    }
}

pub(crate) fn resolve_var_path<'a>(vars: &'a BTreeMap<String, Value>, expr: &str) -> Option<&'a Value> {
    let key = expr.trim();
    if let Some(direct) = vars.get(key) {
        return Some(direct);
    }
    let mut parts = key.split('.');
    let root = parts.next()?;
    let mut cur = vars.get(root)?;
    for seg in parts {
        cur = match cur {
            Value::Object(map) => map.get(seg)?,
            Value::Array(arr) => arr.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

pub(crate) fn interpolate_vars(template: &str, vars: &BTreeMap<String, Value>) -> String {
    if vars.is_empty() || !template.contains("{{") {
        return template.to_string();
    }
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let key = after[..end].trim();
        if let Some(val) = resolve_var_path(vars, key) {
            match val {
                Value::String(s) => out.push_str(s),
                other => out.push_str(&other.to_string()),
            }
        } else {
            out.push_str(&rest[start..start + 2 + end + 2]);
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

pub(crate) fn interpolate_locator(
    locator: &SemanticLocator,
    vars: &BTreeMap<String, Value>,
) -> SemanticLocator {
    if vars.is_empty() {
        return locator.clone();
    }
    SemanticLocator {
        ref_id: locator.ref_id.as_deref().map(|s| interpolate_vars(s, vars)),
        test_id: locator.test_id.as_deref().map(|s| interpolate_vars(s, vars)),
        aria_label: locator
            .aria_label
            .as_deref()
            .map(|s| interpolate_vars(s, vars)),
        role: locator.role.as_deref().map(|s| interpolate_vars(s, vars)),
        text_anchor: locator
            .text_anchor
            .as_deref()
            .map(|s| interpolate_vars(s, vars)),
        css_selector: locator
            .css_selector
            .as_deref()
            .map(|s| interpolate_vars(s, vars)),
        name_attr: locator
            .name_attr
            .as_deref()
            .map(|s| interpolate_vars(s, vars)),
    }
}

/// Resolves template `{{var}}` references inside a [`BrowserRunStep`] before passing it to
/// [`BrowserRunGuard::before_step`] so templated URLs, selectors, upload filenames, and readonly
/// JS expressions can never bypass origin policy, SSRF, or sensitive-locator guards.
pub(crate) fn interpolate_step(
    step: &BrowserRunStep,
    vars: &BTreeMap<String, Value>,
) -> BrowserRunStep {
    if vars.is_empty() {
        return step.clone();
    }
    let action = match &step.action {
        BrowserRunStepAction::Navigate { url } => BrowserRunStepAction::Navigate {
            url: interpolate_vars(url, vars),
        },
        BrowserRunStepAction::PageFetch {
            url,
            method,
            headers,
            body,
        } => BrowserRunStepAction::PageFetch {
            url: interpolate_vars(url, vars),
            method: method.clone(),
            headers: headers.clone(),
            body: body.as_deref().map(|b| interpolate_vars(b, vars)),
        },
        BrowserRunStepAction::NewTab { url } => BrowserRunStepAction::NewTab {
            url: url.as_deref().map(|u| interpolate_vars(u, vars)),
        },
        BrowserRunStepAction::Fill {
            locator,
            value,
            is_secret,
        } => BrowserRunStepAction::Fill {
            locator: interpolate_locator(locator, vars),
            value: if *is_secret {
                value.clone()
            } else {
                interpolate_vars(value, vars)
            },
            is_secret: *is_secret,
        },
        BrowserRunStepAction::SelectOption {
            locator,
            label,
            value,
            index,
        } => BrowserRunStepAction::SelectOption {
            locator: interpolate_locator(locator, vars),
            label: label.as_deref().map(|s| interpolate_vars(s, vars)),
            value: value.as_deref().map(|s| interpolate_vars(s, vars)),
            index: *index,
        },
        BrowserRunStepAction::PasteRich {
            locator,
            text,
            html,
        } => BrowserRunStepAction::PasteRich {
            locator: interpolate_locator(locator, vars),
            text: interpolate_vars(text, vars),
            html: html.as_deref().map(|s| interpolate_vars(s, vars)),
        },
        BrowserRunStepAction::UploadFiles { locator, paths } => BrowserRunStepAction::UploadFiles {
            locator: interpolate_locator(locator, vars),
            paths: paths.iter().map(|p| interpolate_vars(p, vars)).collect(),
        },
        BrowserRunStepAction::EvalReadonly { expression } => BrowserRunStepAction::EvalReadonly {
            expression: interpolate_vars(expression, vars),
        },
        BrowserRunStepAction::WaitForFunction {
            expression,
            timeout_ms,
            polling_ms,
        } => BrowserRunStepAction::WaitForFunction {
            expression: interpolate_vars(expression, vars),
            timeout_ms: *timeout_ms,
            polling_ms: *polling_ms,
        },
        other => other.clone(),
    };
    BrowserRunStep {
        action,
        label: step.label.clone(),
        if_visible: step.if_visible.clone(),
        on_error: step.on_error,
        save_as: step.save_as.clone(),
    }
}

pub(crate) fn evaluate_if_var_condition(
    vars: &BTreeMap<String, Value>,
    var_name: &str,
    equals: Option<&Value>,
    contains: Option<&str>,
    negate: bool,
) -> bool {
    let val = resolve_var_path(vars, var_name);
    let raw_match = if let Some(expected) = equals {
        val == Some(expected)
    } else if let Some(needle) = contains {
        let resolved_needle = interpolate_vars(needle, vars);
        match val {
            Some(Value::String(s)) => s.contains(&resolved_needle),
            Some(Value::Array(arr)) => arr.iter().any(|item| match item {
                Value::String(s) => s == &resolved_needle,
                other => other.to_string() == resolved_needle,
            }),
            Some(other) => other.to_string().contains(&resolved_needle),
            None => false,
        }
    } else {
        match val {
            None | Some(Value::Null) | Some(Value::Bool(false)) => false,
            Some(Value::String(s)) => !s.is_empty(),
            Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
            Some(Value::Array(a)) => !a.is_empty(),
            Some(Value::Object(m)) => !m.is_empty(),
            Some(Value::Bool(true)) => true,
        }
    };
    if negate { !raw_match } else { raw_match }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_single_step(
    backend: &dyn BrowserSessionBackend,
    guard: &dyn BrowserRunGuard,
    step_index: usize,
    step: &BrowserRunStep,
    vars: &BTreeMap<String, Value>,
    last_obs_seq: &mut u64,
    tracker: &mut RoundStatusTracker,
    tab_registry: &mut RunTabRegistry,
    space_id: u64,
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
        BrowserRunStepAction::GoBack => {
            backend.go_back().await?;
            let cur = backend.current_url().await.ok();
            url = cur.clone();
            value = Some(json!({ "ok": true, "url": cur }));
        }
        BrowserRunStepAction::GoForward => {
            backend.go_forward().await?;
            let cur = backend.current_url().await.ok();
            url = cur.clone();
            value = Some(json!({ "ok": true, "url": cur }));
        }
        BrowserRunStepAction::Reload => {
            backend.reload().await?;
            let cur = backend.current_url().await.ok();
            url = cur.clone();
            value = Some(json!({ "ok": true, "url": cur }));
        }
        BrowserRunStepAction::Fill {
            locator,
            value: raw_val,
            is_secret,
        } => {
            let loc = interpolate_locator(locator, vars);
            let fill_val = if *is_secret {
                raw_val.clone()
            } else {
                interpolate_vars(raw_val, vars)
            };
            let out = backend.fill_locator(&loc, &fill_val, *is_secret).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.clone();
            recorded_action = Some(RecordedActionKind::Fill {
                locator: loc,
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
            let loc = interpolate_locator(locator, vars);
            let out = backend.click_locator(&loc).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.clone();
            recorded_action = Some(RecordedActionKind::Click { locator: loc });
        }
        BrowserRunStepAction::DblClick { locator } => {
            let loc = interpolate_locator(locator, vars);
            let out = backend
                .click_locator_with_options(&loc, &ClickOptions::double_click())
                .await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.clone();
            recorded_action = Some(RecordedActionKind::Click { locator: loc });
        }
        BrowserRunStepAction::RightClick { locator } => {
            let loc = interpolate_locator(locator, vars);
            let out = backend
                .click_locator_with_options(&loc, &ClickOptions::right_click())
                .await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.clone();
            recorded_action = Some(RecordedActionKind::Click { locator: loc });
        }
        BrowserRunStepAction::ClickCoords {
            x,
            y,
            button,
            click_count,
        } => {
            let btn = match button
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("right") => PointerButton::Right,
                Some("middle") => PointerButton::Middle,
                _ => PointerButton::Left,
            };
            let opts = ClickOptions {
                button: btn,
                click_count: click_count.unwrap_or(1).clamp(1, 3),
                ..ClickOptions::left()
            };
            let out = backend.click_coords_with_options(*x, *y, &opts).await?;
            cursor_x = out.x.or(Some(*x));
            cursor_y = out.y.or(Some(*y));
        }
        BrowserRunStepAction::Hover { locator } => {
            let loc = interpolate_locator(locator, vars);
            let out = backend.hover_locator(&loc).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.clone();
            recorded_action = Some(RecordedActionKind::Hover { locator: loc });
        }
        BrowserRunStepAction::Drag {
            source,
            target,
            from_x,
            from_y,
            to_x,
            to_y,
        } => {
            let resolved_src = source.as_ref().map(|l| interpolate_locator(l, vars));
            let resolved_dst = target.as_ref().map(|l| interpolate_locator(l, vars));
            let out = match (&resolved_src, &resolved_dst) {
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
            recorded_action = Some(RecordedActionKind::Drag {
                source: resolved_src,
                target: resolved_dst,
                from_x: *from_x,
                from_y: *from_y,
                to_x: *to_x,
                to_y: *to_y,
            });
        }
        BrowserRunStepAction::SelectOption {
            locator,
            label,
            value: opt_val,
            index,
        } => {
            let loc = interpolate_locator(locator, vars);
            let resolved_label = label.as_deref().map(|l| interpolate_vars(l, vars));
            let resolved_val = opt_val.as_deref().map(|v| interpolate_vars(v, vars));
            let out = backend
                .select_option_locator(
                    &loc,
                    resolved_label.as_deref(),
                    resolved_val.as_deref(),
                    *index,
                )
                .await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector;
            recorded_action = Some(RecordedActionKind::SelectOption {
                locator: loc,
                value: resolved_val,
                label: resolved_label,
                index: *index,
            });
        }
        BrowserRunStepAction::PressKey {
            key,
            locator,
            modifiers,
        } => {
            let loc = locator.as_ref().map(|l| interpolate_locator(l, vars));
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
                .press_key_with_options(key, loc.as_ref(), mod_mask)
                .await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.or(out.extracted_text);
            if let Some(ref baseline) = pre_baseline {
                let _ = crate::observer::adaptive_post_action_probe_with_baseline(
                    backend, baseline, 50, 250, 800,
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
                let resolved = interpolate_locator(loc, vars);
                let out = backend.scroll_target_into_view_or_container(&resolved).await?;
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
            let loc = interpolate_locator(locator, vars);
            let resolved_text = interpolate_vars(text, vars);
            let resolved_html = html.as_deref().map(|h| interpolate_vars(h, vars));
            let out = backend
                .paste_rich_text(&loc, &resolved_text, resolved_html.as_deref())
                .await?;
            cursor_x = out.x;
            cursor_y = out.y;
            recorded_action = Some(RecordedActionKind::PasteRich {
                locator: loc,
                text: resolved_text,
                html: resolved_html,
            });
        }
        BrowserRunStepAction::UploadFiles { locator, paths } => {
            let loc = interpolate_locator(locator, vars);
            if paths.is_empty() {
                return Err(BotBrowserError::ScriptValidation(
                    "upload_files requires at least one path".to_string(),
                ));
            }
            let mut resolved_strs = Vec::with_capacity(paths.len());
            let mut path_bufs = Vec::with_capacity(paths.len());
            for raw in paths {
                let rendered = interpolate_vars(raw, vars);
                let pb = PathBuf::from(&rendered);
                if rendered.trim().is_empty()
                    || pb
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    return Err(BotBrowserError::Sandbox(format!(
                        "refusing unsafe upload path '{rendered}'"
                    )));
                }
                resolved_strs.push(rendered);
                path_bufs.push(pb);
            }
            let out = backend.upload_sandboxed_files(&loc, &path_bufs).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector;
            recorded_action = Some(RecordedActionKind::UploadFiles {
                locator: loc,
                paths: resolved_strs,
            });
        }
        BrowserRunStepAction::HandleDialog {
            accept,
            prompt_text,
        } => {
            let resolved_prompt = prompt_text.as_deref().map(|p| interpolate_vars(p, vars));
            let _ = backend
                .handle_js_dialog(*accept, resolved_prompt.as_deref())
                .await?;
            recorded_action = Some(RecordedActionKind::HandleDialog {
                accept: *accept,
                prompt_text: resolved_prompt,
            });
        }
        BrowserRunStepAction::WaitForSelector {
            locator,
            timeout_ms,
        } => {
            let loc = interpolate_locator(locator, vars);
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).min(30_000);
            let out = backend.wait_for_locator(&loc, t).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            recorded_action = Some(RecordedActionKind::WaitFor {
                locator: loc,
                timeout_ms: t,
            });
        }
        BrowserRunStepAction::WaitForSelectorState {
            locator,
            state,
            timeout_ms,
        } => {
            let loc = interpolate_locator(locator, vars);
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).min(30_000);
            let out = backend.wait_for_locator_state(&loc, *state, t).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = Some(format!("state={state:?}"));
        }
        BrowserRunStepAction::WaitForUrl {
            pattern,
            timeout_ms,
        } => {
            let want = interpolate_vars(pattern, vars);
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).clamp(1, 30_000);
            let matched = wait_for_url_cancellable(backend, guard, step_index, &want, t).await?;
            url = Some(matched.clone());
            value = Some(Value::String(matched));
            recorded_action = Some(RecordedActionKind::WaitForUrl {
                pattern: want,
                timeout_ms: Some(t),
            });
        }
        BrowserRunStepAction::WaitForText { text, timeout_ms } => {
            let want = interpolate_vars(text, vars);
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).min(30_000);
            let loc = SemanticLocator::by_text(&want);
            let out = backend.wait_for_locator(&loc, t).await?;
            cursor_x = out.x;
            cursor_y = out.y;
        }
        BrowserRunStepAction::WaitForFunction {
            expression,
            timeout_ms,
            polling_ms,
        } => {
            let expr = interpolate_vars(expression, vars);
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).clamp(50, 30_000);
            let poll = polling_ms.unwrap_or(100).clamp(25, 2_000);
            let eval = backend.wait_for_function(&expr, t, poll).await?;
            value = Some(eval.value);
        }
        BrowserRunStepAction::WaitForDownload { timeout_ms } => {
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).clamp(50, 180_000);
            let rec = backend.wait_for_download(t).await?;
            detail = Some(rec.file_name.clone());
            value = Some(serde_json::to_value(&rec).unwrap_or(Value::Null));
        }
        BrowserRunStepAction::WaitForPopup { timeout_ms } => {
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).clamp(50, 30_000);
            let pop = backend.wait_for_popup(t).await?;
            detail = Some(pop.url.clone());
            value = Some(serde_json::to_value(&pop).unwrap_or(Value::Null));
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
                if is_ws_real && poll_iter % 3 == 0 {
                    let _ = tokio::time::timeout(Duration::from_millis(250), backend.current_url())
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
            let loc = interpolate_locator(locator, vars);
            let text = backend.extract_text_locator(&loc).await?;
            value = Some(Value::String(text));
            let key = step
                .save_as
                .clone()
                .unwrap_or_else(|| format!("extract_{step_index}"));
            recorded_action = Some(RecordedActionKind::ExtractText {
                locator: loc,
                output_key: key,
            });
        }
        BrowserRunStepAction::EvalReadonly { expression } => {
            let expr = interpolate_vars(expression, vars);
            let res = backend.evaluate_readonly_isolated(&expr).await?;
            value = Some(res.value);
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
            let loc = interpolate_locator(locator, vars);
            let out = backend.wait_for_locator(&loc, 1_500).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            recorded_action = Some(RecordedActionKind::AssertVisible { locator: loc });
        }
        BrowserRunStepAction::AssertText {
            locator,
            expected,
            exact,
        } => {
            let loc = interpolate_locator(locator, vars);
            let want = interpolate_vars(expected, vars);
            let actual = backend.extract_text_locator(&loc).await?;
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
                locator: loc,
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
            recorded_action = Some(RecordedActionKind::Screenshot {
                name: None,
                full_page: Some(*full_page),
            });
        }
        BrowserRunStepAction::NewTab { url: tab_url } => {
            let Some((host, _)) = backend.cef_surface_target() else {
                return Err(BotBrowserError::Unsupported(
                    "new_tab requires a multi-tab CEF host or BrowserCodeRunner host".to_string(),
                ));
            };
            let target_url = match tab_url.as_deref() {
                Some(raw) if !raw.trim().is_empty() => {
                    let rendered = interpolate_vars(raw, vars);
                    let (canon, _) = validate_and_canonicalize_navigation_url(&rendered, None, &[])?;
                    canon
                }
                _ => "about:blank".to_string(),
            };
            let tid = host.open_tab(&target_url, false, true);
            let label = format!("p{}", tab_registry.next_label_num);
            tab_registry.next_label_num += 1;
            tab_registry.tabs.push((label.clone(), tid));
            tracker.add_page(
                space_id,
                RoundStatusPage {
                    label: label.clone(),
                    title: target_url.clone(),
                    target_id: tid.to_string(),
                    opened_by: PageOrigin::Agent,
                    created_in_task: true,
                },
            );
            value = Some(json!({ "label": label, "tab_id": tid, "url": target_url }));
            detail = Some(format!("opened {label} (tab_id={tid})"));
        }
        BrowserRunStepAction::SwitchTab {
            label,
            target_id,
            index,
        } => {
            let Some((host, _)) = backend.cef_surface_target() else {
                return Err(BotBrowserError::Unsupported(
                    "switch_tab requires a multi-tab CEF host or BrowserCodeRunner host"
                        .to_string(),
                ));
            };
            let Some((lbl, tid)) =
                tab_registry.resolve(label.as_deref(), target_id.as_deref(), *index)
            else {
                return Err(BotBrowserError::ScriptReplay(
                    "switch_tab could not resolve target tab".to_string(),
                ));
            };
            host.focus_tab(tid);
            value = Some(json!({ "label": lbl, "tab_id": tid }));
            detail = Some(format!("switched to {lbl}"));
        }
        BrowserRunStepAction::CloseTab { label, target_id } => {
            let Some((host, _)) = backend.cef_surface_target() else {
                return Err(BotBrowserError::Unsupported(
                    "close_tab requires a multi-tab CEF host or BrowserCodeRunner host".to_string(),
                ));
            };
            let Some((lbl, tid)) =
                tab_registry.resolve(label.as_deref(), target_id.as_deref(), None)
            else {
                return Err(BotBrowserError::ScriptReplay(
                    "close_tab could not resolve target tab".to_string(),
                ));
            };
            host.close_tab(tid);
            tab_registry.tabs.retain(|(_, id)| *id != tid);
            tracker.remove_page(space_id, &lbl);
            value = Some(json!({ "closed": true, "label": lbl, "tab_id": tid }));
            detail = Some(format!("closed {lbl}"));
        }
        BrowserRunStepAction::ForEach { .. } | BrowserRunStepAction::IfVar { .. } => {
            return Err(BotBrowserError::ScriptReplay(
                "control-flow step must be handled by BrowserRunEngine dispatcher".to_string(),
            ));
        }
    }

    if url.is_none() {
        url = backend.current_url().await.ok();
    }

    let raw_popups = backend.take_recent_popups();
    let mut popups = Vec::with_capacity(raw_popups.len());
    for pop in &raw_popups {
        let entry = if pop.url.is_empty() {
            pop.target_id.clone()
        } else {
            format!("{} ({})", pop.target_id, pop.url)
        };
        popups.push(entry);
        let pop_label = format!("p{}", tab_registry.next_label_num);
        tab_registry.next_label_num += 1;
        tracker.add_page(
            space_id,
            RoundStatusPage {
                label: pop_label.clone(),
                title: if pop.title.is_empty() {
                    pop.url.clone()
                } else {
                    pop.title.clone()
                },
                target_id: pop.target_id.clone(),
                opened_by: PageOrigin::Agent,
                created_in_task: true,
            },
        );
        tracker.record_unhandled_page(UnhandledPageNotice {
            space_id,
            target_id: pop.target_id.clone(),
            label: pop_label,
            opener_label: Some("p1".to_string()),
            url: (!pop.url.is_empty()).then(|| pop.url.clone()),
        });
    }
    let dialog = backend.active_js_dialog().map(|d| d.summary());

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
            popups,
            dialog,
            transient_events,
        },
        cursor_x,
        cursor_y,
        snapshot,
        screenshot_b64,
        recorded_action,
    })
}

async fn wait_for_url_cancellable(
    backend: &dyn BrowserSessionBackend,
    guard: &dyn BrowserRunGuard,
    step_index: usize,
    pattern: &str,
    timeout_ms: u64,
) -> Result<String, BotBrowserError> {
    if guard.is_cancelled().await {
        return Err(BotBrowserError::ControlCancelled(format!(
            "cancelled during wait_for_url at step {step_index}"
        )));
    }
    let cancel_fut = async {
        loop {
            tokio::time::sleep(Duration::from_millis(60)).await;
            if guard.is_cancelled().await {
                break;
            }
        }
    };
    tokio::select! {
        res = backend.wait_for_url_match(pattern, timeout_ms) => res,
        _ = cancel_fut => Err(BotBrowserError::ControlCancelled(format!(
            "cancelled during wait_for_url at step {step_index}"
        ))),
    }
}
