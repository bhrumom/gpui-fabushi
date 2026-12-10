//! Multi-action CUA batching engine (`computer_run_steps`), stale-token 1x self-heal,
//! mid-batch dialog/focus-shift detection, consecutive single-action `BatchNudgeTracker`,
//! and bounded sandboxed flow runner (`CuaScriptFlowRunner`).
//!
//! Security & reliability invariants:
//! - Hard cap of [`MAX_CUA_BATCH_STEPS`] (64) actions plus at most 1 trailing `observe:{}` block.
//! - Every step is pre-validated and normalized via [`OperatorNormalizer`]; browser/CDP shadow
//!   actions are unconditionally rejected before step 0 executes.
//! - Stale `element_token` self-heal retries AT MOST ONCE per step and ONLY when an updated AX
//!   tree yields a strictly unique `(role, label)` match (0 or >=2 matches fail closed).

use std::collections::{HashMap, VecDeque};

use gpui_telegram_proto::computer_contracts::{
    ActionTarget, InputDeliveryMode, RichCuaAction, WindowCaptureMode, WindowInfoDto,
};
use gpui_telegram_proto::remote_control_contracts::AccessibilityNodeDto;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use super::policy::{CuaToolActionClass, classify_computer_tool};
use super::recovery_hint::{
    CuaActionEffect, OperatorNormalizer, RecoveryHintContext, build_recovery_hint_and_next_call,
    clamp_recovery_hint,
};

/// Maximum number of sequential actions permitted in a single `computer_run_steps` batch.
pub const MAX_CUA_BATCH_STEPS: usize = 64;
/// Maximum single-step wait duration permitted inside a batch (10 seconds).
pub const MAX_BATCH_WAIT_MS: u32 = 10_000;
/// Consecutive single-action mutating calls before emitting a `batch_nudge` hint.
pub const BATCH_NUDGE_THRESHOLD: u32 = 2;

pub use super::script_flow::{
    CuaFlowOp, CuaScriptFlowRunner, MAX_SCRIPT_FLOW_DEPTH, MAX_SCRIPT_FLOW_STEPS,
};

const MAX_TRACKED_NUDGE_SESSIONS: usize = 256;

fn default_true() -> bool {
    true
}

/// Optional trailing observation block executed once at the end of a [`CuaBatchRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CuaBatchObserveConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_screenshot: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_mode: Option<WindowCaptureMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_accessibility_tree: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_image_dimension: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u32>,
}

/// Single step inside a [`CuaBatchRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CuaBatchStep {
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ActionTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<InputDeliveryMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub som_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coord_space: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modifiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub button: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_frame_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_post_screenshot: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rich_action: Option<RichCuaAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_args: Option<Value>,
}

/// Multi-step batch execution request (`computer_run_steps`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CuaBatchRequest {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ActionTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<InputDeliveryMode>,
    #[serde(default)]
    pub steps: Vec<CuaBatchStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observe: Option<CuaBatchObserveConfig>,
    #[serde(default = "default_true")]
    pub stop_on_first_failure: bool,
    #[serde(default = "default_true")]
    pub auto_heal_stale_token: bool,
    #[serde(default = "default_true")]
    pub detect_focus_or_dialog_shift: bool,
}

impl Default for CuaBatchRequest {
    fn default() -> Self {
        Self {
            session_id: "default".to_string(),
            target: None,
            delivery: None,
            steps: Vec::new(),
            observe: None,
            stop_on_first_failure: true,
            auto_heal_stale_token: true,
            detect_focus_or_dialog_shift: true,
        }
    }
}

/// Pre-validation error raised before any action in a batch executes.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CuaBatchValidationError {
    #[error("batch must contain at least 1 step (got 0)")]
    EmptySteps,
    #[error("batch exceeds maximum of {max} steps (got {got})")]
    TooManySteps { got: usize, max: usize },
    #[error("step #{index} has empty action name")]
    EmptyAction { index: usize },
    #[error("step #{index} action `{action}` is blocked browser/CDP shadow tool")]
    BlockedBrowserShadow { index: usize, action: String },
    #[error("step #{index} invalid action `{action}`: {reason}")]
    InvalidStep {
        index: usize,
        action: String,
        reason: String,
    },
}

/// Pre-validated, normalized step ready for sequential dispatch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedBatchStep {
    pub index: usize,
    pub action: String,
    pub target: ActionTarget,
    pub delivery: InputDeliveryMode,
    pub step: CuaBatchStep,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub normalization_notes: Vec<String>,
}

/// Validated execution plan produced by [`CuaBatchExecutionPlan::compile`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CuaBatchExecutionPlan {
    pub session_id: String,
    pub steps: Vec<PlannedBatchStep>,
    pub observe: Option<CuaBatchObserveConfig>,
    pub stop_on_first_failure: bool,
    pub auto_heal_stale_token: bool,
    pub detect_focus_or_dialog_shift: bool,
}

impl CuaBatchExecutionPlan {
    /// Pre-validates and normalizes every step in `req` fail-closed before execution begins.
    pub fn compile(req: &CuaBatchRequest) -> Result<Self, CuaBatchValidationError> {
        if req.steps.is_empty() {
            return Err(CuaBatchValidationError::EmptySteps);
        }
        if req.steps.len() > MAX_CUA_BATCH_STEPS {
            return Err(CuaBatchValidationError::TooManySteps {
                got: req.steps.len(),
                max: MAX_CUA_BATCH_STEPS,
            });
        }

        let default_target = req.target.clone().unwrap_or_default();
        let default_delivery = req.delivery.unwrap_or(InputDeliveryMode::Auto);
        let mut planned = Vec::with_capacity(req.steps.len());

        for (index, raw_step) in req.steps.iter().enumerate() {
            let trimmed_action = raw_step.action.trim();
            if trimmed_action.is_empty() {
                return Err(CuaBatchValidationError::EmptyAction { index });
            }
            if classify_computer_tool(trimmed_action) == CuaToolActionClass::BlockedBrowserShadow {
                return Err(CuaBatchValidationError::BlockedBrowserShadow {
                    index,
                    action: trimmed_action.to_string(),
                });
            }

            let raw_val = raw_step
                .raw_args
                .clone()
                .unwrap_or_else(|| serde_json::to_value(raw_step).unwrap_or_else(|_| json!({})));
            let normalized = OperatorNormalizer::normalize(trimmed_action, &raw_val, None);
            if classify_computer_tool(&normalized.action)
                == CuaToolActionClass::BlockedBrowserShadow
            {
                return Err(CuaBatchValidationError::BlockedBrowserShadow {
                    index,
                    action: normalized.action,
                });
            }

            let mut step = raw_step.clone();
            step.action = normalized.action.clone();
            if let Some(obj) = normalized.args.as_object() {
                if step.x.is_none() {
                    step.x = obj
                        .get("x")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok());
                }
                if step.y.is_none() {
                    step.y = obj
                        .get("y")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok());
                }
                if step.end_x.is_none() {
                    step.end_x = obj
                        .get("end_x")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok());
                }
                if step.end_y.is_none() {
                    step.end_y = obj
                        .get("end_y")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok());
                }
                if step.scroll_x.is_none() {
                    step.scroll_x = obj
                        .get("scroll_x")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok());
                }
                if step.scroll_y.is_none() {
                    step.scroll_y = obj
                        .get("scroll_y")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok());
                }
                if step.key.is_none() {
                    step.key = obj
                        .get("key")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                }
                if step.modifiers.is_empty() {
                    if let Some(arr) = obj.get("modifiers").and_then(Value::as_array) {
                        step.modifiers = arr
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .collect();
                    }
                }
                if step.coord_space.is_none() {
                    step.coord_space = normalized.coord_space.clone();
                }
            }
            if let Some(ms) = step.wait_ms {
                step.wait_ms = Some(ms.min(MAX_BATCH_WAIT_MS));
            }
            validate_planned_step(index, &step)?;

            let target = step.target.clone().unwrap_or_else(|| default_target.clone());
            let delivery = step.delivery.unwrap_or(default_delivery);
            planned.push(PlannedBatchStep {
                index,
                action: step.action.clone(),
                target,
                delivery,
                step,
                normalization_notes: normalized.notes,
            });
        }

        Ok(Self {
            session_id: req.session_id.clone(),
            steps: planned,
            observe: req.observe.clone(),
            stop_on_first_failure: req.stop_on_first_failure,
            auto_heal_stale_token: req.auto_heal_stale_token,
            detect_focus_or_dialog_shift: req.detect_focus_or_dialog_shift,
        })
    }
}

fn validate_planned_step(index: usize, step: &CuaBatchStep) -> Result<(), CuaBatchValidationError> {
    let act = step.action.as_str();
    match act {
        "type" | "set_value" => {
            if step.text.as_deref().is_none_or(str::is_empty) {
                return Err(CuaBatchValidationError::InvalidStep {
                    index,
                    action: act.to_string(),
                    reason: "requires non-empty `text`".to_string(),
                });
            }
        }
        "focus_and_type" => {
            if step.text.as_deref().is_none_or(str::is_empty)
                || ((step.x.is_none() || step.y.is_none())
                    && step.som_id.is_none()
                    && step.element_token.is_none())
            {
                return Err(CuaBatchValidationError::InvalidStep {
                    index,
                    action: act.to_string(),
                    reason: "requires `text` and `(x, y)` or `som_id`/`element_token`".to_string(),
                });
            }
        }
        "key" | "hotkey" => {
            if step.key.as_deref().map(str::trim).is_none_or(str::is_empty) {
                return Err(CuaBatchValidationError::InvalidStep {
                    index,
                    action: act.to_string(),
                    reason: "requires non-empty `key`".to_string(),
                });
            }
        }
        "drag" => {
            if step.x.is_none() || step.y.is_none() || step.end_x.is_none() || step.end_y.is_none()
            {
                return Err(CuaBatchValidationError::InvalidStep {
                    index,
                    action: act.to_string(),
                    reason: "requires `x`, `y`, `end_x`, `end_y`".to_string(),
                });
            }
        }
        "click" | "right_click" | "middle_click" | "double_click" | "triple_click" | "press"
        | "focus" => {
            let has_target = step.element_token.as_deref().is_some_and(|s| !s.trim().is_empty())
                || step.som_id.is_some()
                || (step.x.is_some() && step.y.is_some());
            if !has_target {
                return Err(CuaBatchValidationError::InvalidStep {
                    index,
                    action: act.to_string(),
                    reason: "requires `element_token`, `som_id`, or `(x, y)`".to_string(),
                });
            }
        }
        "move" => {
            if (step.x.is_none() || step.y.is_none()) && step.som_id.is_none() {
                return Err(CuaBatchValidationError::InvalidStep {
                    index,
                    action: act.to_string(),
                    reason: "requires `(x, y)` or `som_id`".to_string(),
                });
            }
        }
        "scroll" | "wait" | "mouse_down" | "mouse_up" | "parallel_mouse_drag" | "invoke_menu"
        | "window_manage" | "launch_app" | "kill_app" | "clipboard_read" | "clipboard_write"
        | "activate" | "focus_window" | "raise" | "screenshot" => {}
        other => {
            return Err(CuaBatchValidationError::InvalidStep {
                index,
                action: other.to_string(),
                reason: "unsupported batch step action".to_string(),
            });
        }
    }
    Ok(())
}

/// Reason a batch terminated early before completing all steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CuaBatchInterruptReason {
    StepFailed,
    DialogOpened {
        window_id: u64,
        title: String,
    },
    FocusShifted {
        from_window_id: u64,
        to_window_id: u64,
        to_app: String,
    },
    StaleTokenUnrecoverable,
    BudgetExceeded,
}

/// Per-step execution result inside [`CuaBatchResult`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CuaBatchStepOutcome {
    pub step_index: usize,
    pub action: String,
    pub ok: bool,
    pub effect: CuaActionEffect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub healed_element_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_call: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Aggregated result returned by `computer_run_steps`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CuaBatchResult {
    pub ok: bool,
    pub executed_steps: usize,
    pub total_steps: usize,
    pub healed_tokens: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted_by: Option<CuaBatchInterruptReason>,
    pub steps: Vec<CuaBatchStepOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trailing_observation: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_call: Option<Value>,
    pub total_duration_ms: u64,
}

impl CuaBatchResult {
    /// Builds a finalized batch result, attaching a bounded recovery hint on early interruption.
    pub fn finalize(
        total_steps: usize,
        steps: Vec<CuaBatchStepOutcome>,
        interrupted_by: Option<CuaBatchInterruptReason>,
        trailing_observation: Option<Value>,
        total_duration_ms: u64,
        pid: Option<u32>,
        window_id: Option<u64>,
    ) -> Self {
        let executed_steps = steps.len();
        let healed_tokens = steps
            .iter()
            .filter(|s| s.healed_element_token.is_some())
            .count();
        let all_ok = interrupted_by.is_none()
            && executed_steps == total_steps
            && steps.iter().all(|s| s.ok);

        let (hint, next_call) = if all_ok {
            (None, None)
        } else if let Some(last_failed) = steps.iter().rev().find(|s| !s.ok) {
            if last_failed.hint.is_some() || last_failed.next_call.is_some() {
                (last_failed.hint.clone(), last_failed.next_call.clone())
            } else {
                let guidance = build_recovery_hint_and_next_call(&RecoveryHintContext {
                    tool_name: "computer_run_steps".to_string(),
                    action: last_failed.action.clone(),
                    effect: last_failed.effect,
                    refusal_code: last_failed.refusal_code.clone(),
                    raw_error: last_failed.error.clone(),
                    pid,
                    window_id,
                    ..Default::default()
                });
                (Some(guidance.hint), guidance.next_call)
            }
        } else {
            let reason_text = match &interrupted_by {
                Some(CuaBatchInterruptReason::DialogOpened { title, .. }) => format!(
                    "Batch stopped because a new dialog `{title}` appeared mid-sequence. Inspect the dialog via computer_windows / computer_window_state."
                ),
                Some(CuaBatchInterruptReason::FocusShifted { to_app, .. }) => format!(
                    "Batch stopped because foreground focus shifted unexpectedly to `{to_app}`. Re-observe before continuing."
                ),
                Some(CuaBatchInterruptReason::StaleTokenUnrecoverable) => {
                    "Batch stopped because stale element_token could not be uniquely re-matched. Refresh computer_window_state.".to_string()
                }
                Some(CuaBatchInterruptReason::BudgetExceeded) => {
                    "Batch stopped because the CUA trajectory budget was reached.".to_string()
                }
                _ => "Batch stopped early; re-observe window state before retrying.".to_string(),
            };
            (
                Some(clamp_recovery_hint(&reason_text)),
                Some(json!({
                    "tool": "computer_windows",
                    "arguments": { "include_apps": true }
                })),
            )
        };

        Self {
            ok: all_ok,
            executed_steps,
            total_steps,
            healed_tokens,
            interrupted_by,
            steps,
            trailing_observation,
            hint,
            next_call,
            total_duration_ms,
        }
    }
}

/// Returns `true` when an error message indicates a stale or expired AX `element_token`.
pub fn is_stale_element_token_error(raw_error: &str) -> bool {
    let lower = raw_error.trim().to_ascii_lowercase();
    lower.contains("stale_element_token")
        || lower.contains("stale element token")
        || lower.contains("unknown element_token")
        || lower.contains("snapshot expired")
        || lower.contains("invalidated_snapshot")
}

/// Attempts a 1x fail-closed stale-token self-heal by searching a freshly captured AX tree for a
/// **strictly unique** node matching `(expected_role, expected_label)`.
///
/// Returns `Some(new_token)` ONLY when exactly one node matches and yields a token distinct from
/// `old_token`; returns `None` on zero matches, missing role+label criteria, or ambiguous >=2 matches.
pub fn find_unique_stale_token_replacement(
    tree: &AccessibilityNodeDto,
    expected_role: Option<&str>,
    expected_label: Option<&str>,
    old_token: &str,
) -> Option<String> {
    let role_want = expected_role
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let label_want = expected_label
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if role_want.is_none() && label_want.is_none() {
        return None;
    }

    let mut matches = Vec::new();
    collect_matching_tokens(
        tree,
        role_want.as_deref(),
        label_want.as_deref(),
        old_token.trim(),
        &mut matches,
    );
    if matches.len() == 1 {
        matches.pop()
    } else {
        None
    }
}

fn collect_matching_tokens(
    node: &AccessibilityNodeDto,
    role_want: Option<&str>,
    label_want: Option<&str>,
    old_token: &str,
    out: &mut Vec<String>,
) {
    let role_ok = match role_want {
        Some(want) => {
            let actual = node.role.trim().to_ascii_lowercase();
            actual == want || actual.strip_prefix("ax") == Some(want)
        }
        None => true,
    };
    let label_ok = match label_want {
        Some(want) => node
            .name
            .as_deref()
            .map(|n| n.trim().to_ascii_lowercase() == want)
            .unwrap_or(false),
        None => true,
    };
    if role_ok && label_ok {
        if let Some(tok) = node
            .element_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty() && *t != old_token)
        {
            out.push(tok.to_string());
        }
    }
    for child in &node.children {
        collect_matching_tokens(child, role_want, label_want, old_token, out);
    }
}

/// Detects unexpected mid-batch modal/dialog openings on the target PID or sudden focus shifts
/// to a different foreground window so multi-step batches stop cleanly instead of clicking blindly.
pub fn detect_mid_batch_focus_or_dialog_shift(
    target_pid: u32,
    target_window_id: u64,
    before_window_ids: &[u64],
    after_windows: &[WindowInfoDto],
) -> Option<CuaBatchInterruptReason> {
    // 1. New window/dialog/sheet popped up on the same PID that did not exist before the step.
    for win in after_windows {
        if win.pid == target_pid
            && win.window_id != target_window_id
            && !win.minimized
            && !before_window_ids.contains(&win.window_id)
        {
            return Some(CuaBatchInterruptReason::DialogOpened {
                window_id: win.window_id,
                title: win.title.clone(),
            });
        }
    }

    // 2. Focus suddenly shifted away from the previously focused target window to another app/window.
    let target_was_focused = after_windows
        .iter()
        .any(|w| w.window_id == target_window_id && w.focused);
    if !target_was_focused {
        if let Some(other_focused) = after_windows
            .iter()
            .find(|w| w.focused && !w.minimized && w.window_id != target_window_id && w.pid != target_pid)
        {
            return Some(CuaBatchInterruptReason::FocusShifted {
                from_window_id: target_window_id,
                to_window_id: other_focused.window_id,
                to_app: other_focused.app_name.clone(),
            });
        }
    }
    None
}

/// Per-session tracker emitting a concise `batch_nudge` after [`BATCH_NUDGE_THRESHOLD`] (2)
/// consecutive single-action mutating tool calls, encouraging `computer_run_steps` batching.
#[derive(Debug, Default)]
pub struct BatchNudgeTracker {
    state: Mutex<BatchNudgeState>,
}

#[derive(Debug, Default)]
struct BatchNudgeState {
    order: VecDeque<String>,
    counts: HashMap<String, u32>,
}

impl BatchNudgeTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a single-action mutating CUA call for `session_id` and returns a `batch_nudge`
    /// hint once the session reaches 2+ consecutive single-action calls.
    pub fn record_single_action(&self, session_id: &str) -> Option<String> {
        let key = session_id.trim();
        let norm = if key.is_empty() { "default" } else { key };
        let mut guard = self.state.lock();
        if !guard.counts.contains_key(norm) {
            while guard.order.len() >= MAX_TRACKED_NUDGE_SESSIONS {
                if let Some(evicted) = guard.order.pop_front() {
                    guard.counts.remove(&evicted);
                } else {
                    break;
                }
            }
            guard.order.push_back(norm.to_string());
        }
        let entry = guard.counts.entry(norm.to_string()).or_insert(0);
        *entry = entry.saturating_add(1);
        if *entry >= BATCH_NUDGE_THRESHOLD {
            Some(clamp_recovery_hint(
                "Tip: you executed multiple single-step CUA calls in a row. Batch sequential actions + 1 trailing `observe:{}` into ONE `computer_run_steps` call to cut latency and tokens.",
            ))
        } else {
            None
        }
    }

    /// Resets the consecutive single-action counter when the model uses `computer_run_steps`.
    pub fn record_batch_call(&self, session_id: &str) {
        self.reset(session_id);
    }

    /// Clears the counter for `session_id`.
    pub fn reset(&self, session_id: &str) {
        let key = session_id.trim();
        let norm = if key.is_empty() { "default" } else { key };
        self.state.lock().counts.remove(norm);
    }

    /// Returns the current consecutive single-action count for `session_id`.
    pub fn consecutive_count(&self, session_id: &str) -> u32 {
        let key = session_id.trim();
        let norm = if key.is_empty() { "default" } else { key };
        self.state.lock().counts.get(norm).copied().unwrap_or(0)
    }
}
