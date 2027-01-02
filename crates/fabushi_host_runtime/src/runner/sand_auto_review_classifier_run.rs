use std::time::Instant;

use serde::Serialize;
use serde_json::Value;

pub const SAND_AUTO_REVIEW_BLOCK_REASON: &str = "Blocked by Auto-review";
pub const SAND_AUTO_REVIEW_CLASSIFIER_MAX_ATTEMPTS: u32 = 1;
pub const SAND_AUTO_REVIEW_CLASSIFIER_TIMEOUT_MS: u64 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoReviewClassifierDecision {
    Allow,
    Block {
        reason: String,
        proposed_rule: Option<String>,
    },
    Reject {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmartModeClassifierDecision {
    Allow,
    Block,
    Unspecified,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmartModeClassifierSuccess {
    pub decision: SmartModeClassifierDecision,
    pub block_reason: Option<String>,
    pub proposed_allow_rule: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmartModeClassifierResult {
    Success(SmartModeClassifierSuccess),
    Error {
        failure_reason: Option<String>,
        retryable: Option<bool>,
    },
    Missing,
    Failure,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoReviewClassifierError {
    Aborted(String),
    Timeout(String),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmartModeClassifierMeasurementKind {
    Started,
    Call,
    Exception,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SmartModeClassifierMeasurement {
    pub kind: SmartModeClassifierMeasurementKind,
    pub mode: String,
    pub action_kind: String,
    pub surface_label: Option<String>,
    pub timeout_ms: Option<u64>,
    pub has_target: Option<bool>,
    pub has_target_arguments: Option<bool>,
    pub outcome: Option<String>,
    pub decision: Option<String>,
    pub has_reason: Option<bool>,
    pub latency_ms: Option<f64>,
    pub retry_count: Option<u32>,
    pub failure_reason: Option<String>,
    pub retryable: Option<bool>,
}

pub struct AutoReviewClassifierRequest<'a, Target, Message> {
    pub tool_call_id: &'a str,
    pub parent_conversation_id: &'a str,
    pub mode: &'a str,
    pub target: Target,
    pub conversation_context: Vec<Message>,
    pub workspace_paths: &'a [String],
    pub suppress_tool_call_id_logging: bool,
    pub max_attempts: u32,
}

pub trait SandAutoReviewClassifierExecutor<Target, Message> {
    fn execute(
        &mut self,
        request: AutoReviewClassifierRequest<'_, Target, Message>,
    ) -> Result<SmartModeClassifierResult, AutoReviewClassifierError>;

    fn record_measurement(&mut self, _measurement: SmartModeClassifierMeasurement) {}
}

fn target_measurement<Target: Serialize>(target: &Target) -> (String, Option<String>, bool) {
    let Ok(value) = serde_json::to_value(target) else {
        return ("unknown".into(), None, false);
    };
    let Some(object) = value.as_object() else {
        return ("unknown".into(), None, false);
    };
    let action = object
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "unknown".into());
    let action_kind = match action.as_str() {
        "shell" | "mcp" | "sand_computer" | "web_fetch" | "fetch_mcp_resource" => action,
        _ => "other".into(),
    };
    let arguments = object.get("arguments").filter(|value| !value.is_null());
    let surface_label = arguments
        .and_then(Value::as_object)
        .and_then(|arguments| arguments.get("execution_surface"))
        .and_then(Value::as_str)
        .filter(|surface| matches!(*surface, "host_machine" | "isolated_box"))
        .map(str::to_string);
    (action_kind, surface_label, arguments.is_some())
}

fn elapsed_ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1_000.0
}

