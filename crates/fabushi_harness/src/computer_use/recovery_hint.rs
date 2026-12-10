//! Closed `ActionResult` recovery hint & safe `next_call` generator, LLM operator normalizer,
//! and per-trajectory CUA budget guard.
//!
//! Design invariants:
//! - Every recovery hint is strictly bounded (`<= MAX_RECOVERY_HINT_CHARS` Unicode chars).
//! - Generated `next_call` payloads are ALWAYS safe to invoke immediately: never escalate to
//!   `foreground` on `screen_locked` or `background_uipi_blocked`, and never blindly retry
//!   non-idempotent typing/text mutation after `unverifiable` without observing first.
//! - [`OperatorNormalizer`] strips all forbidden host-authority trust keys before normalizing
//!   action aliases, coordinate arrays, and `0..999` / image-space coordinates into logical space.

use gpui_telegram_proto::computer_contracts::InputDeliveryMode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::policy::sanitize_computer_tool_args;

/// Maximum length (in Unicode scalar values) of an actionable recovery hint.
pub const MAX_RECOVERY_HINT_CHARS: usize = 240;

pub use super::budget_guard::{
    CuaBudgetConfig, CuaBudgetExceeded, CuaBudgetSnapshot, CuaSessionBudgetRegistry,
    CuaTrajectoryBudgetGuard, ENV_CUA_MAX_IMAGE_TOKENS, ENV_CUA_MAX_STEPS,
    ENV_CUA_MAX_USD_BUDGET,
};

/// Closed `ActionResult` effect classification matching `trycua/cua` `action-result-contract`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CuaActionEffect {
    #[default]
    Confirmed,
    Partial,
    Unverifiable,
    SuspectedNoop,
    Refused,
}

impl CuaActionEffect {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Partial => "partial",
            Self::Unverifiable => "unverifiable",
            Self::SuspectedNoop => "suspected_noop",
            Self::Refused => "refused",
        }
    }

    pub fn parse_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "confirmed" | "ok" | "applied" => Some(Self::Confirmed),
            "partial" => Some(Self::Partial),
            "unverifiable" | "unknown" => Some(Self::Unverifiable),
            "suspected_noop" | "noop" => Some(Self::SuspectedNoop),
            "refused" | "denied" | "error" | "failed" => Some(Self::Refused),
            _ => None,
        }
    }
}

/// Readback commit state for text-input / `set_value` mutations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CuaCommitState {
    Committed,
    NotCommitted,
    #[default]
    Unproven,
}

impl CuaCommitState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Committed => "committed",
            Self::NotCommitted => "not_committed",
            Self::Unproven => "unproven",
        }
    }

    pub fn parse_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "committed" => Some(Self::Committed),
            "not_committed" => Some(Self::NotCommitted),
            "unproven" => Some(Self::Unproven),
            _ => None,
        }
    }
}

/// Context passed into [`build_recovery_hint_and_next_call`] to synthesize deterministic recovery.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecoveryHintContext {
    pub tool_name: String,
    pub action: String,
    pub effect: CuaActionEffect,
    pub refusal_code: Option<String>,
    pub raw_error: Option<String>,
    pub pid: Option<u32>,
    pub window_id: Option<u64>,
    pub element_token: Option<String>,
    pub som_id: Option<u32>,
    pub capture_id: Option<String>,
    pub delivery: Option<InputDeliveryMode>,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub text: Option<String>,
    pub key: Option<String>,
}

/// Bounded recovery guidance and immediately-executable safe `next_call`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecoveryGuidance {
    pub hint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_call: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_escalation: Option<String>,
}

/// Clamps any hint string cleanly to `<= MAX_RECOVERY_HINT_CHARS` Unicode scalar values.
pub fn clamp_recovery_hint(raw: &str) -> String {
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= MAX_RECOVERY_HINT_CHARS {
        return normalized;
    }
    let mut out: String = normalized
        .chars()
        .take(MAX_RECOVERY_HINT_CHARS.saturating_sub(1))
        .collect();
    out.push('…');
    out
}

fn observe_window_next_call(ctx: &RecoveryHintContext, include_screenshot: bool) -> Value {
    if let Some(pid) = ctx.pid.filter(|&p| p > 0) {
        let mut args = Map::new();
        args.insert("pid".into(), json!(pid));
        if let Some(wid) = ctx.window_id {
            args.insert("window_id".into(), json!(wid));
        }
        args.insert("since".into(), json!("latest"));
        args.insert("capture_mode".into(), json!(if include_screenshot { "som" } else { "ax" }));
        json!({
            "tool": "computer_window_state",
            "arguments": Value::Object(args),
        })
    } else {
        json!({
            "tool": "computer_windows",
            "arguments": { "include_apps": true },
        })
    }
}

fn foreground_retry_next_call(ctx: &RecoveryHintContext) -> Option<Value> {
    let action = ctx.action.trim();
    if action.is_empty() {
        return None;
    }
    let mut args = Map::new();
    args.insert("action".into(), json!(action));
    if let (Some(pid), Some(wid)) = (ctx.pid.filter(|&p| p > 0), ctx.window_id) {
        args.insert(
            "target".into(),
            json!({ "kind": "window", "pid": pid, "window_id": wid }),
        );
    }
    args.insert("delivery".into(), json!("foreground"));
    if let Some(tok) = ctx.element_token.as_deref().filter(|s| !s.trim().is_empty()) {
        args.insert("element_token".into(), json!(tok));
    }
    if let Some(sid) = ctx.som_id {
        args.insert("som_id".into(), json!(sid));
    }
    if let (Some(x), Some(y)) = (ctx.x, ctx.y) {
        args.insert("x".into(), json!(x));
        args.insert("y".into(), json!(y));
    }
    if let Some(text) = ctx.text.as_deref() {
        args.insert("text".into(), json!(text));
    }
    if let Some(key) = ctx.key.as_deref().filter(|s| !s.trim().is_empty()) {
        args.insert("key".into(), json!(key));
    }
    args.insert("include_post_screenshot".into(), json!(true));
    Some(json!({
        "tool": "computer_use",
        "arguments": Value::Object(args),
    }))
}

fn detect_canonical_refusal_code(ctx: &RecoveryHintContext) -> Option<String> {
    if let Some(code) = ctx
        .refusal_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(code.to_ascii_lowercase());
    }
    let lower = ctx
        .raw_error
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    for code in [
        "background_uipi_blocked",
        "background_occluded",
        "background_unavailable",
        "same_pid_keyboard_ambiguity",
        "off_space_or_ax_unresolved",
        "minimized_or_hidden_window",
        "owner_pid_mismatch",
        "window_not_found",
        "screen_locked",
        "app_unresponsive",
        "unsupported_delivery",
        "stale_element_token",
        "stale_capture_id",
        "capture_id_consumed",
        "ambiguous_window_target",
        "window_scope_unproven",
    ] {
        if lower.contains(code) {
            return Some(code.to_string());
        }
    }
    None
}

/// Synthesizes a closed, bounded (`<= 240` chars) recovery `hint` and immediately-safe `next_call`
/// for any CUA refusal, `suspected_noop`, `unverifiable`, or `partial` outcome.
pub fn build_recovery_hint_and_next_call(ctx: &RecoveryHintContext) -> RecoveryGuidance {
    let refusal_code = detect_canonical_refusal_code(ctx);
    let is_text_mutation = matches!(
        ctx.action.trim().to_ascii_lowercase().as_str(),
        "type" | "type_text" | "type_string" | "set_value" | "focus_and_type"
    );

    if let Some(code) = refusal_code.as_deref() {
        let (hint, next_call, escalation) = match code {
            "screen_locked" => (
                "Host screen is locked; never escalate to foreground. Wait for the user to unlock before retrying.",
                None,
                None,
            ),
            "background_uipi_blocked" => (
                "Target process runs elevated (UIPI blocked). Do not retry foreground; inform user or target a non-elevated window.",
                None,
                None,
            ),
            "background_occluded" | "background_unavailable" | "same_pid_keyboard_ambiguity" => (
                "Background delivery was refused by this window toolkit. Retry this single step with delivery=\"foreground\" (prior focus/cursor auto-restore) or use an element_token.",
                foreground_retry_next_call(ctx).or_else(|| Some(observe_window_next_call(ctx, true))),
                Some("foreground".to_string()),
            ),
            "off_space_or_ax_unresolved" | "unsupported_delivery" | "window_scope_unproven" => (
                "Window is off-Space or background scope is unproven. Refresh state with computer_window_state or escalate this action to delivery=\"foreground\".",
                foreground_retry_next_call(ctx).or_else(|| Some(observe_window_next_call(ctx, true))),
                Some("foreground".to_string()),
            ),
            "minimized_or_hidden_window" => {
                let restore = ctx
                    .pid
                    .filter(|&p| p > 0)
                    .zip(ctx.window_id)
                    .map(|(pid, window_id)| {
                        json!({
                            "tool": "computer_window_manage",
                            "arguments": { "pid": pid, "window_id": window_id, "op": "restore" }
                        })
                    })
                    .unwrap_or_else(|| observe_window_next_call(ctx, false));
                (
                    "Target window is minimized or hidden. Restore it via computer_window_manage(op=\"restore\") before sending input.",
                    Some(restore),
                    None,
                )
            }
            "window_not_found" | "owner_pid_mismatch" | "ambiguous_window_target" => (
                "Window target is missing, ambiguous, or changed PID. Call computer_windows to select an exact (pid, window_id).",
                Some(json!({
                    "tool": "computer_windows",
                    "arguments": { "include_apps": true }
                })),
                None,
            ),
            "stale_element_token" => (
                "element_token is stale because the window tree changed. Refresh via computer_window_state(since=\"latest\") and re-acquire the token.",
                Some(observe_window_next_call(ctx, true)),
                None,
            ),
            "stale_capture_id" | "capture_id_consumed" => (
                "One-use capture_id was already consumed or invalidated by window drift. Capture a fresh SoM snapshot before clicking pixels.",
                Some(observe_window_next_call(ctx, true)),
                None,
            ),
            "app_unresponsive" => (
                "Target application main thread timed out. Re-inspect window list briefly before retrying.",
                Some(json!({
                    "tool": "computer_windows",
                    "arguments": { "include_apps": false }
                })),
                None,
            ),
            _ => (
                "Action was refused; inspect current window state before retrying.",
                Some(observe_window_next_call(ctx, true)),
                None,
            ),
        };
        return RecoveryGuidance {
            hint: clamp_recovery_hint(hint),
            next_call,
            recommended_escalation: escalation,
        };
    }

    match ctx.effect {
        CuaActionEffect::Confirmed => RecoveryGuidance {
            hint: clamp_recovery_hint("Action confirmed with observed UI state."),
            next_call: None,
            recommended_escalation: None,
        },
        CuaActionEffect::SuspectedNoop => {
            let can_escalate = ctx.delivery == Some(InputDeliveryMode::Background)
                && !is_text_mutation
                && ctx.pid.is_some();
            let (hint, next_call, escalation) = if can_escalate {
                (
                    "No visual or AX change detected after background action (suspected_noop). Retry once with delivery=\"foreground\" or inspect via computer_window_state.",
                    foreground_retry_next_call(ctx).or_else(|| Some(observe_window_next_call(ctx, true))),
                    Some("foreground".to_string()),
                )
            } else {
                (
                    "No visual or AX change detected (suspected_noop). Re-observe with computer_window_state(since=\"latest\") and check element_token/som_id before retrying.",
                    Some(observe_window_next_call(ctx, true)),
                    None,
                )
            };
            RecoveryGuidance {
                hint: clamp_recovery_hint(hint),
                next_call,
                recommended_escalation: escalation,
            }
        }
        CuaActionEffect::Unverifiable => {
            let hint = if is_text_mutation {
                "Text input could not be verified automatically. Do NOT blindly retype (risks duplicate text); call computer_window_state(since=\"latest\") first."
            } else {
                "Action effect is unverifiable; call computer_window_state(since=\"latest\") or computer_verify_state before retrying."
            };
            RecoveryGuidance {
                hint: clamp_recovery_hint(hint),
                next_call: Some(observe_window_next_call(ctx, true)),
                recommended_escalation: None,
            }
        }
        CuaActionEffect::Partial => RecoveryGuidance {
            hint: clamp_recovery_hint(
                "Action only partially completed; inspect current window state via computer_window_state(since=\"latest\") to finish remaining steps.",
            ),
            next_call: Some(observe_window_next_call(ctx, true)),
            recommended_escalation: None,
        },
        CuaActionEffect::Refused => RecoveryGuidance {
            hint: clamp_recovery_hint(
                "Action failed; call computer_window_state(since=\"latest\") to inspect current UI before retrying.",
            ),
            next_call: Some(observe_window_next_call(ctx, true)),
            recommended_escalation: None,
        },
    }
}

/// Optional screenshot-to-logical geometry hint for [`OperatorNormalizer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoordGeometryHint {
    pub image_width: u32,
    pub image_height: u32,
    pub logical_width: u32,
    pub logical_height: u32,
}

impl CoordGeometryHint {
    pub fn scale_point(&self, x: i32, y: i32, coord_space: &str) -> (i32, i32) {
        if self.logical_width == 0 || self.logical_height == 0 {
            return (x, y);
        }
        match coord_space {
            "normalized_1000" => {
                let nx = (x.clamp(0, 1000) as f64) / 1000.0;
                let ny = (y.clamp(0, 1000) as f64) / 1000.0;
                (
                    (nx * (self.logical_width as f64)).round() as i32,
                    (ny * (self.logical_height as f64)).round() as i32,
                )
            }
            "image" if self.image_width > 0 && self.image_height > 0 => {
                let sx = (self.logical_width as f64) / (self.image_width as f64);
                let sy = (self.logical_height as f64) / (self.image_height as f64);
                (
                    ((x as f64) * sx).round() as i32,
                    ((y as f64) * sy).round() as i32,
                )
            }
            _ => (x, y),
        }
    }
}

/// Output produced by [`OperatorNormalizer::normalize`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalizedOperatorCall {
    pub action: String,
    pub args: Value,
    pub coord_space: Option<String>,
    pub notes: Vec<String>,
}

/// Normalizes common VLM/LLM computer-use hallucinations into canonical Fabushi CUA 2.0 actions
/// and argument shapes (`left_click`->`click`, `coordinate:[x,y]`->`x,y`, `hotkey`->`key`+`modifiers`,
/// `0..999`/image coordinates->logical space) while stripping forbidden trust keys.
pub struct OperatorNormalizer;

impl OperatorNormalizer {
    pub fn normalize(
        raw_action: &str,
        raw_args: &Value,
        geometry: Option<&CoordGeometryHint>,
    ) -> NormalizedOperatorCall {
        let (mut sanitized, stripped) = sanitize_computer_tool_args(raw_args);
        let mut notes = Vec::new();
        if !stripped.is_empty() {
            notes.push(format!("stripped_trust_keys:{}", stripped.len()));
        }

        let Some(map) = sanitized.as_object_mut() else {
            return NormalizedOperatorCall {
                action: normalize_action_name(raw_action),
                args: sanitized,
                coord_space: None,
                notes,
            };
        };

        let mut action = normalize_action_name(raw_action);
        if action != raw_action.trim().to_ascii_lowercase() {
            notes.push(format!("action:{raw_action}->{action}"));
        }

        // Normalize tuple/array coordinate hallucinations into scalar x, y / end_x, end_y.
        if !map.contains_key("x") || !map.contains_key("y") {
            if let Some((px, py)) = extract_xy_pair(
                map,
                &["coordinate", "coordinates", "point", "position", "pos", "start_coordinate", "from"],
            ) {
                map.entry("x".to_string()).or_insert_with(|| json!(px));
                map.entry("y".to_string()).or_insert_with(|| json!(py));
                notes.push("expanded_coordinate_array".to_string());
            }
        }
        if !map.contains_key("end_x") || !map.contains_key("end_y") {
            if let Some((ex, ey)) =
                extract_xy_pair(map, &["end_coordinate", "to", "target_coordinate", "dest"])
            {
                map.entry("end_x".to_string()).or_insert_with(|| json!(ex));
                map.entry("end_y".to_string()).or_insert_with(|| json!(ey));
                notes.push("expanded_end_coordinate_array".to_string());
            }
        }

        // Normalize directional scroll aliases (`scroll_up`/`scroll_down`/`direction`+`amount`).
        normalize_scroll_args(raw_action, &mut action, map, &mut notes);

        // Normalize `click` + `button`/`clicks` into canonical click verbs.
        if action == "click" {
            let button = map
                .get("button")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase());
            let clicks = map
                .get("clicks")
                .or_else(|| map.get("count"))
                .and_then(Value::as_u64);
            match (button.as_deref(), clicks) {
                (Some("right" | "secondary"), _) => {
                    action = "right_click".to_string();
                    notes.push("button:right->right_click".to_string());
                }
                (Some("middle"), _) => {
                    action = "middle_click".to_string();
                    notes.push("button:middle->middle_click".to_string());
                }
                (_, Some(2)) => {
                    action = "double_click".to_string();
                    notes.push("clicks:2->double_click".to_string());
                }
                (_, Some(3)) => {
                    action = "triple_click".to_string();
                    notes.push("clicks:3->triple_click".to_string());
                }
                _ => {}
            }
        }

        // Normalize hotkey/keypress chords (`keys: ["cmd", "c"]` or `key: "cmd+c"`).
        if matches!(action.as_str(), "hotkey" | "key") {
            normalize_hotkey_args(&mut action, map, &mut notes);
        }

        // Normalize coordinate space aliases & optionally convert to logical space.
        let mut coord_space = map
            .get("coord_space")
            .or_else(|| map.get("coordinate_space"))
            .and_then(Value::as_str)
            .and_then(normalize_coord_space_name);

        if let (Some(space), Some(geom)) = (coord_space.as_deref(), geometry) {
            if matches!(space, "normalized_1000" | "image") {
                if let (Some(x), Some(y)) = (
                    map.get("x").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok()),
                    map.get("y").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok()),
                ) {
                    let (lx, ly) = geom.scale_point(x, y, space);
                    map.insert("x".into(), json!(lx));
                    map.insert("y".into(), json!(ly));
                    notes.push(format!("scaled_xy:{space}->logical"));
                }
                if let (Some(ex), Some(ey)) = (
                    map.get("end_x").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok()),
                    map.get("end_y").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok()),
                ) {
                    let (lx, ly) = geom.scale_point(ex, ey, space);
                    map.insert("end_x".into(), json!(lx));
                    map.insert("end_y".into(), json!(ly));
                    notes.push(format!("scaled_end_xy:{space}->logical"));
                }
                coord_space = Some("logical".to_string());
            }
        }
        if let Some(ref space) = coord_space {
            map.insert("coord_space".into(), json!(space));
        }

        map.insert("action".into(), json!(action));
        NormalizedOperatorCall {
            action,
            args: sanitized,
            coord_space,
            notes,
        }
    }
}

/// Normalizes LLM action verb aliases into canonical Fabushi CUA 2.0 action names.
pub fn normalize_action_name(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "left_click" | "mouse_click" | "click_at" | "tap" => "click".to_string(),
        "right_click" | "context_click" | "secondary_click" => "right_click".to_string(),
        "middle_click" => "middle_click".to_string(),
        "double_click" | "dblclick" | "double_tap" => "double_click".to_string(),
        "triple_click" => "triple_click".to_string(),
        "mouse_move" | "move_cursor" | "hover" => "move".to_string(),
        "mouse_down" | "mouse_button_down" => "mouse_down".to_string(),
        "mouse_up" | "mouse_button_up" => "mouse_up".to_string(),
        "mouse_drag" | "drag_to" | "left_click_drag" => "drag".to_string(),
        "parallel_drag" | "parallel_mouse_drag" => "parallel_mouse_drag".to_string(),
        "scroll_wheel" | "scroll_up" | "scroll_down" | "scroll_left" | "scroll_right" => {
            "scroll".to_string()
        }
        "type_text" | "type_string" | "input_text" | "write_text" => "type".to_string(),
        "focus_and_type" | "click_and_type" => "focus_and_type".to_string(),
        "press_key" | "key_press" | "keypress" => "key".to_string(),
        "shortcut" | "key_combo" | "hotkey" => "hotkey".to_string(),
        "menu" | "invoke_menu" | "menu_item" => "invoke_menu".to_string(),
        "window_manage" | "manage_window" | "set_window_frame" => "window_manage".to_string(),
        "open_app" | "launch_app" => "launch_app".to_string(),
        "kill_app" | "quit_app" | "terminate_app" => "kill_app".to_string(),
        "clipboard_get" | "clipboard_read" => "clipboard_read".to_string(),
        "clipboard_set" | "clipboard_write" => "clipboard_write".to_string(),
        other => other.to_string(),
    }
}

fn normalize_coord_space_name(raw: &str) -> Option<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "logical" | "points" | "pt" => Some("logical".to_string()),
        "image" | "pixel" | "pixels" | "px" | "screenshot" => Some("image".to_string()),
        "normalized" | "normalized_1000" | "0..999" | "0..1000" | "gemini" => {
            Some("normalized_1000".to_string())
        }
        _ => None,
    }
}

fn extract_xy_pair(map: &Map<String, Value>, keys: &[&str]) -> Option<(i32, i32)> {
    for key in keys {
        let Some(val) = map.get(*key) else {
            continue;
        };
        if let Some(arr) = val.as_array() {
            if arr.len() >= 2 {
                let x = arr[0].as_f64().map(|v| v.round() as i32)?;
                let y = arr[1].as_f64().map(|v| v.round() as i32)?;
                return Some((x, y));
            }
        } else if let Some(obj) = val.as_object() {
            let x = obj.get("x").and_then(Value::as_f64).map(|v| v.round() as i32)?;
            let y = obj.get("y").and_then(Value::as_f64).map(|v| v.round() as i32)?;
            return Some((x, y));
        }
    }
    None
}

fn normalize_scroll_args(
    raw_action: &str,
    action: &mut String,
    map: &mut Map<String, Value>,
    notes: &mut Vec<String>,
) {
    if action != "scroll" {
        return;
    }
    if map.contains_key("scroll_x") || map.contains_key("scroll_y") {
        return;
    }
    let raw_lc = raw_action.trim().to_ascii_lowercase();
    let dir = map
        .get("direction")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .or_else(|| match raw_lc.as_str() {
            "scroll_up" => Some("up".to_string()),
            "scroll_down" => Some("down".to_string()),
            "scroll_left" => Some("left".to_string()),
            "scroll_right" => Some("right".to_string()),
            _ => None,
        });
    let amount = map
        .get("amount")
        .or_else(|| map.get("clicks"))
        .or_else(|| map.get("delta"))
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .map(|v| v.abs().clamp(1, 2000))
        .unwrap_or(180);
    if let Some(direction) = dir {
        match direction.as_str() {
            "up" => {
                map.insert("scroll_y".into(), json!(amount));
                notes.push("scroll_dir:up".to_string());
            }
            "down" => {
                map.insert("scroll_y".into(), json!(-amount));
                notes.push("scroll_dir:down".to_string());
            }
            "left" => {
                map.insert("scroll_x".into(), json!(-amount));
                notes.push("scroll_dir:left".to_string());
            }
            "right" => {
                map.insert("scroll_x".into(), json!(amount));
                notes.push("scroll_dir:right".to_string());
            }
            _ => {}
        }
    }
}

fn normalize_hotkey_args(
    action: &mut String,
    map: &mut Map<String, Value>,
    notes: &mut Vec<String>,
) {
    if let Some(keys_arr) = map.get("keys").and_then(Value::as_array).cloned() {
        let parts: Vec<String> = keys_arr
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if let Some((last, mods)) = parts.split_last() {
            if !map.contains_key("key") {
                map.insert("key".into(), json!(last));
            }
            if !mods.is_empty() && !map.contains_key("modifiers") {
                map.insert("modifiers".into(), json!(mods));
                *action = "hotkey".to_string();
                notes.push("expanded_keys_array".to_string());
            }
        }
    } else if let Some(key_str) = map.get("key").and_then(Value::as_str).map(str::to_string) {
        if key_str.contains('+') && !map.contains_key("modifiers") {
            let parts: Vec<String> = key_str
                .split('+')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if let Some((last, mods)) = parts.split_last() {
                if !mods.is_empty() {
                    map.insert("key".into(), json!(last));
                    map.insert("modifiers".into(), json!(mods));
                    *action = "hotkey".to_string();
                    notes.push("split_key_chord".to_string());
                }
            }
        }
    }
}
