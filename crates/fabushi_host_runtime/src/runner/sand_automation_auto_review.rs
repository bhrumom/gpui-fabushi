use serde_json::{Map, Value, json};

use crate::automations::automation::describe_trigger;
use crate::automations::automation_trigger::{
    serialize_stored_trigger, trigger_schedule,
};

use super::sand_auto_review::{
    SandAutoReviewController, SandAutoReviewDecision, SandAutoReviewExpiryPolicy,
    SandAutoReviewMode, SandAutoReviewRequest, SandAutoReviewRequestOutcome,
    SandAutoReviewSurface, fingerprint_sand_auto_review_target,
};
use super::sand_auto_review_classifier_run::{
    AutoReviewClassifierDecision, AutoReviewClassifierError,
};
use super::sand_auto_review_summaries::summarize_sand_automation_write_action;
use super::sand_computer_auto_review::{
    InstructionPermissions, build_project_permissions_context,
};

pub const SAND_AUTOMATION_WRITE_CLASSIFIER_TARGET_ACTION: &str = "sand_automation_write";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationReference {
    pub id: String,
    pub name: String,
    pub body: Option<String>,
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AutomationWriteSpec {
    pub name: String,
    pub prompt: String,
    pub trigger: Value,
    pub is_enabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AutomationWriteTarget {
    pub operation: String,
    pub id: String,
    pub spec: AutomationWriteSpec,
    pub referenced_workflows: Vec<AutomationReference>,
    pub referencing_routines: Vec<AutomationReference>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutomationReviewOutcome {
    Allowed,
    Blocked(String),
}

pub fn build_sand_automation_write_risk_target(
    target: &AutomationWriteTarget,
) -> Value {
    build_sand_automation_write_risk_target_with_permissions(
        target,
        None,
        None,
        None,
    )
}

pub fn build_sand_automation_write_risk_target_with_permissions(
    target: &AutomationWriteTarget,
    personal: Option<&InstructionPermissions>,
    user: Option<&InstructionPermissions>,
    project: Option<&InstructionPermissions>,
) -> Value {
    let mut arguments = Map::new();
    arguments.insert("surface".into(), Value::String("automation_write".into()));
    arguments.insert("operation".into(), Value::String(target.operation.clone()));
    arguments.insert("automation_id".into(), Value::String(target.id.clone()));
    arguments.insert("name".into(), Value::String(target.spec.name.clone()));
    arguments.insert("prompt".into(), Value::String(target.spec.prompt.clone()));
    arguments.insert(
        "trigger".into(),
        serialize_stored_trigger(&target.spec.trigger),
    );
    if let Some(schedule) = trigger_schedule(&target.spec.trigger) {
        arguments.insert("schedule".into(), Value::String(schedule));
    }
    arguments.insert(
        "trigger_description".into(),
        Value::String(describe_trigger(&target.spec.trigger)),
    );
    arguments.insert("enabled".into(), Value::Bool(target.spec.is_enabled));
    arguments.insert(
        "referenced_workflows".into(),
        Value::Array(
            target
                .referenced_workflows
                .iter()
                .map(|workflow| {
                    let mut value = Map::new();
                    value.insert("id".into(), Value::String(workflow.id.clone()));
                    value.insert("name".into(), Value::String(workflow.name.clone()));
                    if let Some(body) = &workflow.body {
                        value.insert("body".into(), Value::String(body.clone()));
                    }
                    Value::Object(value)
                })
                .collect(),
        ),
    );
    arguments.insert(
        "referencing_routines".into(),
        Value::Array(
            target
                .referencing_routines
                .iter()
                .map(|routine| {
                    let mut value = Map::new();
                    value.insert("id".into(), Value::String(routine.id.clone()));
                    value.insert("name".into(), Value::String(routine.name.clone()));
                    if let Some(prompt) = &routine.prompt {
                        value.insert("prompt".into(), Value::String(prompt.clone()));
                    }
                    Value::Object(value)
                })
                .collect(),
        ),
    );
    if let Some(permissions) = build_project_permissions_context(personal, user, project) {
        arguments.insert("project_permissions".into(), permissions);
    }
    json!({
        "action": SAND_AUTOMATION_WRITE_CLASSIFIER_TARGET_ACTION,
        "arguments": Value::Object(arguments),
    })
}


fn settle(
    outcome: SandAutoReviewRequestOutcome,
    classifier_reason: String,
) -> Result<AutomationReviewOutcome, AutoReviewClassifierError> {
    let decision = match outcome {
        SandAutoReviewRequestOutcome::Immediate(decision) => decision,
        SandAutoReviewRequestOutcome::Pending(pending) => pending.wait().map_err(|error| {
            AutoReviewClassifierError::Failed(format!(
                "Auto-review approval channel closed: {error}"
            ))
        })?,
    };
    Ok(match decision {
        SandAutoReviewDecision::Approved => AutomationReviewOutcome::Allowed,
        SandAutoReviewDecision::Denied { reason } => {
            AutomationReviewOutcome::Blocked(if reason.is_empty() {
                classifier_reason
            } else {
                reason
            })
        }
    })
}

