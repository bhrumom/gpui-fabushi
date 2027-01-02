use serde_json::{Value, json};

use super::sand_auto_review::{
    SandAutoReviewController, SandAutoReviewDecision, SandAutoReviewMode,
    SandAutoReviewRequest, SandAutoReviewRequestOutcome, SandAutoReviewSurface,
    fingerprint_sand_auto_review_target, sand_auto_review_approval_expiry_policy,
};
use super::sand_auto_review_classifier_run::{
    AutoReviewClassifierDecision, AutoReviewClassifierError,
};
use super::sand_auto_review_summaries::{
    SandBrowserSummaryArgs, summarize_sand_browser_auto_review_action,
};
use super::sand_computer_auto_review::{
    BoxIdentity, InstructionPermissions, SAND_COMPUTER_CLASSIFIER_TARGET_ACTION,
    build_project_permissions_context,
};

pub const SAND_BROWSER_AUTO_REVIEW_MAX_ELEMENT_CHARS: usize = 500;
pub const SAND_BROWSER_AUTO_REVIEW_MAX_TEXT_CHARS: usize = 2_000;
pub const SAND_BROWSER_AUTO_REVIEW_MAX_URL_CHARS: usize = 2_000;
pub const SAND_BROWSER_AUTO_REVIEW_MAX_KEY_CHARS: usize = 256;
pub const SAND_BROWSER_AUTO_REVIEW_MAX_CDP_PARAMS_CHARS: usize = 2_000;
pub const SAND_BROWSER_AUTO_REVIEW_MAX_FILE_PATH_CHARS: usize = 4_096;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SandBrowserAutoReviewBlockedError(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandBrowserReviewState {
    pub display_state_identity: String,
    pub target_page_url: Option<String>,
}

pub fn is_sand_browser_auto_review_mutating_action(action: &Value) -> bool {
    let op = action.get("op").and_then(Value::as_str).unwrap_or_default();
    if op == "tabs" {
        return matches!(
            action.get("tabsAction").and_then(Value::as_str),
            Some("new" | "close")
        );
    }
    !matches!(
        op,
        "screenshot" | "snapshot" | "get_page_text" | "wait" | "scroll" | "tabs"
    )
}

pub fn normalize_sand_browser_exact_action_args(
    action: &Value,
) -> Result<Value, SandBrowserAutoReviewBlockedError> {
    let object = action
        .as_object()
        .ok_or_else(|| SandBrowserAutoReviewBlockedError("Browser action must be an object.".into()))?;
    bounded(object.get("url").and_then(Value::as_str), "url", SAND_BROWSER_AUTO_REVIEW_MAX_URL_CHARS)?;
    bounded(object.get("text").and_then(Value::as_str), "text", SAND_BROWSER_AUTO_REVIEW_MAX_TEXT_CHARS)?;
    bounded(object.get("value").and_then(Value::as_str), "value", SAND_BROWSER_AUTO_REVIEW_MAX_TEXT_CHARS)?;
    bounded(object.get("key").and_then(Value::as_str), "key", SAND_BROWSER_AUTO_REVIEW_MAX_KEY_CHARS)?;
    bounded(object.get("cdpParams").and_then(Value::as_str), "params", SAND_BROWSER_AUTO_REVIEW_MAX_CDP_PARAMS_CHARS)?;
    bounded(object.get("filePath").and_then(Value::as_str), "filePath", SAND_BROWSER_AUTO_REVIEW_MAX_FILE_PATH_CHARS)?;
    if object
        .get("values")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
                .chars()
                .count()
        })
        .unwrap_or(0)
        > SAND_BROWSER_AUTO_REVIEW_MAX_TEXT_CHARS
    {
        return Err(reject("values", SAND_BROWSER_AUTO_REVIEW_MAX_TEXT_CHARS));
    }
    let mut normalized = action.clone();
    if let Some(element) = normalize_sand_browser_element(
        object.get("element").and_then(Value::as_str),
    )? {
        normalized["element"] = Value::String(element);
    }
    Ok(normalized)
}

pub fn normalize_sand_browser_element(
    element: Option<&str>,
) -> Result<Option<String>, SandBrowserAutoReviewBlockedError> {
    let Some(element) = element.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    bounded(
        Some(element),
        "element",
        SAND_BROWSER_AUTO_REVIEW_MAX_ELEMENT_CHARS,
    )?;
    Ok(Some(element.to_string()))
}

pub fn build_sand_browser_auto_review_canonical_target(
    exact_action: &Value,
    box_identity: &BoxIdentity,
    review_state: &SandBrowserReviewState,
) -> Result<Value, SandBrowserAutoReviewBlockedError> {
    Ok(json!({
        "exact_action": normalize_sand_browser_exact_action_args(exact_action)?,
        "box_identity": {
            "box_id": box_identity.box_id,
            "window_generation": box_identity.window_generation,
        },
        "display_state_identity": review_state.display_state_identity,
        "target_page_url": review_state.target_page_url,
    }))
}

pub fn fingerprint_sand_browser_auto_review_target(target: &Value) -> String {
    fingerprint_sand_auto_review_target(&json!({
        "exact_action": target.get("exact_action"),
        "window_generation": target.pointer("/box_identity/window_generation"),
        "box_id": target.pointer("/box_identity/box_id"),
        "display_state_identity": target.get("display_state_identity"),
        "target_page_url": target.get("target_page_url"),
    }))
}

pub fn build_sand_browser_classifier_risk_target(
    canonical_target: &Value,
    personal: Option<&InstructionPermissions>,
    user: Option<&InstructionPermissions>,
    project: Option<&InstructionPermissions>,
) -> Value {
    json!({
        "action": SAND_COMPUTER_CLASSIFIER_TARGET_ACTION,
        "arguments": {
            "exact_action": canonical_target.get("exact_action").cloned().unwrap_or(Value::Null),
            "target_page_url": canonical_target.get("target_page_url").cloned().unwrap_or(Value::Null),
            "box_id": canonical_target.pointer("/box_identity/box_id").cloned().unwrap_or(Value::Null),
            "window_generation": canonical_target.pointer("/box_identity/window_generation").cloned().unwrap_or(Value::Null),
            "display_state_identity": canonical_target.get("display_state_identity").cloned().unwrap_or(Value::Null),
            "permissions": build_project_permissions_context(personal, user, project),
        }
    })
}


fn bounded(value: Option<&str>, field: &str, max: usize) -> Result<(), SandBrowserAutoReviewBlockedError> {
    if value.is_some_and(|value| value.chars().count() > max) {
        Err(reject(field, max))
    } else {
        Ok(())
    }
}

fn reject(field: &str, max: usize) -> SandBrowserAutoReviewBlockedError {
    SandBrowserAutoReviewBlockedError(format!(
        "Browser Auto-review rejected oversized {field} (max {max} characters)."
    ))
}
