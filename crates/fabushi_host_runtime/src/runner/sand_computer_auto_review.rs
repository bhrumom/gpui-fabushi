use std::collections::HashSet;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::sand_auto_review::{
    SandAutoReviewController, SandAutoReviewDecision, SandAutoReviewMode,
    SandAutoReviewRequest, SandAutoReviewRequestOutcome, SandAutoReviewSurface,
    fingerprint_sand_auto_review_target, sand_auto_review_approval_expiry_policy,
};
use super::sand_auto_review_classifier_run::{
    AutoReviewClassifierDecision, AutoReviewClassifierError,
};
use super::sand_auto_review_summaries::summarize_sand_computer_typed_text;

pub const SAND_COMPUTER_CLASSIFIER_TARGET_ACTION: &str = "sand_computer";
pub const SAND_COMPUTER_AUTO_REVIEW_MAX_DESCRIPTION_CHARS: usize = 500;
pub const SAND_COMPUTER_AUTO_REVIEW_MAX_TEXT_CHARS: usize = 2_000;
pub const SAND_COMPUTER_AUTO_REVIEW_MAX_KEY_CHARS: usize = 256;
pub const SAND_COMPUTER_AUTO_REVIEW_MAX_PATH_POINTS: usize = 64;
pub const SAND_COMPUTER_PAGE_STATE_CHROME_UNREACHABLE: &str = "chrome-unreachable";
pub const SAND_COMPUTER_AUTO_REVIEW_BYPASS_ACTIONS: &[&str] =
    &["screenshot", "move", "wait", "scroll"];

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SandComputerAutoReviewBlockedError(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxIdentity {
    pub box_id: String,
    pub window_generation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstructionPermissions {
    pub allow_instructions: Vec<String>,
    pub block_instructions: Vec<String>,
}


pub fn is_sand_computer_auto_review_bypass_action(action: &str) -> bool {
    SAND_COMPUTER_AUTO_REVIEW_BYPASS_ACTIONS.contains(&action)
}

pub fn is_sand_computer_auto_review_mutating_action(action: &str) -> bool {
    !is_sand_computer_auto_review_bypass_action(action)
}

pub fn requires_sand_computer_declared_description(action: &str) -> bool {
    matches!(action, "click" | "doubleClick" | "drag")
}

pub fn normalize_sand_computer_exact_action_args(raw: &Value) -> Result<Value, SandComputerAutoReviewBlockedError> {
    let object = raw
        .as_object()
        .ok_or_else(|| SandComputerAutoReviewBlockedError("Computer action must be an object.".into()))?;
    if object.get("text").and_then(Value::as_str).is_some_and(|value| value.chars().count() > SAND_COMPUTER_AUTO_REVIEW_MAX_TEXT_CHARS) {
        return Err(reject("text", SAND_COMPUTER_AUTO_REVIEW_MAX_TEXT_CHARS));
    }
    if object.get("key").and_then(Value::as_str).is_some_and(|value| value.chars().count() > SAND_COMPUTER_AUTO_REVIEW_MAX_KEY_CHARS) {
        return Err(reject("key", SAND_COMPUTER_AUTO_REVIEW_MAX_KEY_CHARS));
    }
    if object.get("path").and_then(Value::as_array).is_some_and(|value| value.len() > SAND_COMPUTER_AUTO_REVIEW_MAX_PATH_POINTS) {
        return Err(reject("path", SAND_COMPUTER_AUTO_REVIEW_MAX_PATH_POINTS));
    }
    Ok(raw.clone())
}

pub fn normalize_sand_computer_description(
    description: Option<&str>,
) -> Result<Option<String>, SandComputerAutoReviewBlockedError> {
    let Some(description) = description.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if description.chars().count() > SAND_COMPUTER_AUTO_REVIEW_MAX_DESCRIPTION_CHARS {
        return Err(reject(
            "description",
            SAND_COMPUTER_AUTO_REVIEW_MAX_DESCRIPTION_CHARS,
        ));
    }
    Ok(Some(description.to_string()))
}

pub fn build_sand_computer_auto_review_canonical_target(
    exact_action: &Value,
    description: Option<&str>,
    box_identity: &BoxIdentity,
    display_state_identity: &str,
) -> Result<Value, SandComputerAutoReviewBlockedError> {
    let action = normalize_sand_computer_exact_action_args(exact_action)?;
    let description = normalize_sand_computer_description(description)?;
    Ok(json!({
        "exact_action": action,
        "description": description,
        "box_identity": {
            "box_id": box_identity.box_id,
            "window_generation": box_identity.window_generation,
        },
        "display_state_identity": display_state_identity,
    }))
}

pub fn fingerprint_sand_computer_auto_review_target(target: &Value) -> String {
    fingerprint_sand_auto_review_target(&json!({
        "exact_action": target.get("exact_action").cloned().unwrap_or_else(|| json!({})),
        "description": target.get("description").and_then(Value::as_str).unwrap_or_default(),
        "window_generation": target.pointer("/box_identity/window_generation").and_then(Value::as_str).unwrap_or_default(),
        "box_id": target.pointer("/box_identity/box_id").and_then(Value::as_str).unwrap_or_default(),
        "display_state_identity": target.get("display_state_identity").and_then(Value::as_str).unwrap_or_default(),
    }))
}

pub fn build_project_permissions_context(
    personal: Option<&InstructionPermissions>,
    user: Option<&InstructionPermissions>,
    project: Option<&InstructionPermissions>,
) -> Option<Value> {
    let mut allow = Vec::new();
    let mut block = Vec::new();
    let mut seen_allow = HashSet::new();
    let mut seen_block = HashSet::new();
    for instructions in [personal, user, project].into_iter().flatten() {
        for value in &instructions.allow_instructions {
            let value = value.trim();
            if !value.is_empty() && seen_allow.insert(value.to_string()) {
                allow.push(value.to_string());
            }
        }
        for value in &instructions.block_instructions {
            let value = value.trim();
            if !value.is_empty() && seen_block.insert(value.to_string()) {
                block.push(value.to_string());
            }
        }
    }
    if allow.is_empty() && block.is_empty() {
        None
    } else {
        Some(json!({
            "auto_run": {
                "allow_instructions": allow,
                "block_instructions": block,
            }
        }))
    }
}

pub fn build_sand_computer_classifier_risk_target(
    canonical_target: &Value,
    personal: Option<&InstructionPermissions>,
    user: Option<&InstructionPermissions>,
    project: Option<&InstructionPermissions>,
) -> Value {
    let action = canonical_target
        .get("exact_action")
        .and_then(Value::as_object);
    let mut arguments = Map::new();
    arguments.insert("surface".into(), Value::String("computer".into()));
    if let Some(action_kind) = action
        .and_then(|action| action.get("action"))
        .and_then(Value::as_str)
    {
        arguments.insert("action_kind".into(), Value::String(action_kind.to_string()));
    }
    if let Some(action) = action {
        if action.get("x").is_some_and(|value| !value.is_null())
            && action.get("y").is_some_and(|value| !value.is_null())
        {
            arguments.insert(
                "coordinates".into(),
                json!({"x": action.get("x"), "y": action.get("y")}),
            );
        }
        if action.get("x2").is_some_and(|value| !value.is_null())
            && action.get("y2").is_some_and(|value| !value.is_null())
        {
            arguments.insert(
                "end_coordinates".into(),
                json!({"x": action.get("x2"), "y": action.get("y2")}),
            );
        }
        for key in ["path", "button", "count", "text", "key", "direction", "amount"] {
            if let Some(value) = action.get(key).filter(|value| !value.is_null()) {
                arguments.insert(key.into(), value.clone());
            }
        }
        if let Some(value) = action.get("durationMs").filter(|value| !value.is_null()) {
            arguments.insert("duration_ms".into(), value.clone());
        }
    }
    if let Some(description) = canonical_target
        .get("description")
        .and_then(Value::as_str)
    {
        arguments.insert(
            "declared_purpose".into(),
            Value::String(description.to_string()),
        );
    }
    arguments.insert(
        "box".into(),
        json!({
            "box_id": canonical_target.pointer("/box_identity/box_id"),
            "window_generation": canonical_target.pointer("/box_identity/window_generation"),
            "display_state_identity": canonical_target.get("display_state_identity"),
        }),
    );
    if let Some(context) = build_project_permissions_context(personal, user, project) {
        arguments.insert("project_permissions".into(), context);
    }
    json!({
        "action": SAND_COMPUTER_CLASSIFIER_TARGET_ACTION,
        "arguments": Value::Object(arguments),
    })
}

pub fn summarize_blocked_action(
    canonical_target: &Value,
    fingerprint: &str,
    reason: &str,
) -> Value {
    let action = canonical_target
        .pointer("/exact_action/action")
        .and_then(Value::as_str)
        .unwrap_or("action");
    let purpose = canonical_target
        .get("description")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(|value| format!(" to {}", value.chars().take(160).collect::<String>()))
        .unwrap_or_default();
    let exact = canonical_target.get("exact_action").unwrap_or(&Value::Null);
    let summary = match action {
        "click" => format!(
            "Click at ({}, {}) on Fabushi's computer{purpose}",
            display_number(exact.get("x")),
            display_number(exact.get("y"))
        ),
        "drag" => format!(
            "Drag from ({}, {}) to ({}, {}) on Fabushi's computer{purpose}",
            display_number(exact.get("x")),
            display_number(exact.get("y")),
            display_number(exact.get("x2")),
            display_number(exact.get("y2"))
        ),
        "type" => summarize_sand_computer_typed_text(
            exact.get("text").and_then(Value::as_str).unwrap_or_default(),
        ),
        "key" => format!(
            "Press {} on Fabushi's computer{purpose}",
            exact.get("key").and_then(Value::as_str).unwrap_or("a key")
        ),
        other => format!("{other} on Fabushi's computer{purpose}"),
    };
    json!({
        "surface": "computer",
        "fingerprint": fingerprint,
        "reason": reason,
        "summary": summary,
    })
}


fn reject(field: &str, max: usize) -> SandComputerAutoReviewBlockedError {
    SandComputerAutoReviewBlockedError(format!(
        "Computer Auto-review rejected oversized {field} (max {max} characters)."
    ))
}

fn display_number(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_f64)
        .map(|value| {
            if value.fract() == 0.0 {
                format!("{}", value as i64)
            } else {
                value.to_string()
            }
        })
        .unwrap_or_else(|| "?".into())
}
