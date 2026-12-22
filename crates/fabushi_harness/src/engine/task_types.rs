//! Durable Task Orchestrator types, 8-state machine, profile conflict locks,
//! monotonic budget limits, and immutable configuration fingerprinting.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::task_whiteboard::{StepCompletionOutput, StepObservation, WhiteboardError};
use crate::storage::StorageError;

/// KV prefix inside `FabushiStateDb::kv_state` for durable orchestrated tasks.
pub const TASK_ORCH_KV_PREFIX: &str = "task_orch:v1:";
/// Maximum structured correction retries granted to the Assessor per plan generation.
pub const MAX_ASSESSMENT_CORRECTIONS: u32 = 2;
/// Maximum unattended crash/transport recoveries before pausing/failing for operator review.
pub const MAX_UNATTENDED_RECOVERIES: u32 = 3;
/// Remaining budget fraction triggering a non-accumulating low-budget notice.
pub const LOW_BUDGET_FRACTION: f64 = 0.15;
/// Maximum skills assigned per step by the Planner.
pub const MAX_PLAN_STEP_SKILLS: usize = 3;
/// Default maximum step attempts per task.
pub const DEFAULT_TASK_MAX_STEPS: u32 = 400;
/// Default maximum executor predictions (substeps) per step.
pub const DEFAULT_TASK_MAX_SUBSTEPS: u32 = 400;
/// Default parallel executor concurrency cap.
pub const DEFAULT_TASK_CONCURRENCY: usize = 4;

/// Lifecycle state of an orchestrated durable task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskLifecycleState {
    Planning,
    Running,
    Pausing,
    Paused,
    AwaitingInput,
    Interrupted,
    Succeeded,
    Failed,
    Stopped,
}

impl TaskLifecycleState {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Planning | Self::Running | Self::Pausing)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Stopped)
    }

    /// Enforces the exact state-transition matrix (same-state progress commits are allowed
    /// for non-terminal states; terminal states reject every mutation).
    pub fn can_transition_to(self, next: Self) -> bool {
        if self.is_terminal() {
            return false;
        }
        if self == next {
            return true;
        }
        match self {
            Self::Planning => matches!(
                next,
                Self::Running
                    | Self::Pausing
                    | Self::Paused
                    | Self::AwaitingInput
                    | Self::Failed
                    | Self::Stopped
                    | Self::Interrupted
            ),
            Self::Running => matches!(
                next,
                Self::Planning
                    | Self::Pausing
                    | Self::Paused
                    | Self::AwaitingInput
                    | Self::Succeeded
                    | Self::Failed
                    | Self::Stopped
                    | Self::Interrupted
            ),
            Self::Pausing => matches!(
                next,
                Self::Paused | Self::AwaitingInput | Self::Stopped | Self::Interrupted
            ),
            Self::Paused | Self::AwaitingInput => matches!(
                next,
                Self::Planning
                    | Self::Running
                    | Self::Pausing
                    | Self::Paused
                    | Self::AwaitingInput
                    | Self::Failed
                    | Self::Stopped
                    | Self::Interrupted
            ),
            Self::Interrupted => matches!(
                next,
                Self::Planning | Self::Running | Self::AwaitingInput | Self::Failed | Self::Stopped
            ),
            Self::Succeeded | Self::Failed | Self::Stopped => false,
        }
    }
}

/// Tri-modal step execution profile determining toolsets and parallel conflict locks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStepProfile {
    ComputerUse,
    BrowserUse,
    TerminalUse,
}

/// Shared execution resources used to serialize conflicting parallel steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionResourceLock {
    Desktop,
    Terminal,
    Workspace,
}

impl TaskStepProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ComputerUse => "computer_use",
            Self::BrowserUse => "browser_use",
            Self::TerminalUse => "terminal_use",
        }
    }

    /// Returns the exclusive resource lock set for `self`:
    /// - `ComputerUse` locks `{Desktop, Terminal, Workspace}` (mutually exclusive with all)
    /// - `BrowserUse` locks `{Desktop}` (runs concurrently with `TerminalUse`!)
    /// - `TerminalUse` locks `{Terminal, Workspace}` (runs concurrently with `BrowserUse`!)
    pub fn resource_locks(self) -> &'static [ExecutionResourceLock] {
        match self {
            Self::ComputerUse => &[
                ExecutionResourceLock::Desktop,
                ExecutionResourceLock::Terminal,
                ExecutionResourceLock::Workspace,
            ],
            Self::BrowserUse => &[ExecutionResourceLock::Desktop],
            Self::TerminalUse => &[
                ExecutionResourceLock::Terminal,
                ExecutionResourceLock::Workspace,
            ],
        }
    }
}

/// Step scheduling mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskExecutionMode {
    #[default]
    Sequential,
    Parallel,
}

/// Monotonic resource limits governing a task (can only tighten on resume).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskBudgetLimits {
    pub max_steps: u32,
    pub max_substeps: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_model_requests: Option<u32>,
    pub concurrency: usize,
}

impl Default for TaskBudgetLimits {
    fn default() -> Self {
        Self {
            max_steps: DEFAULT_TASK_MAX_STEPS,
            max_substeps: DEFAULT_TASK_MAX_SUBSTEPS,
            max_model_requests: None,
            concurrency: DEFAULT_TASK_CONCURRENCY,
        }
    }
}

impl TaskBudgetLimits {
    /// Tightens limits monotonically (`min(saved, incoming)`): resuming can never raise caps.
    pub fn tighten_with(&self, incoming: &Self) -> Self {
        let max_model_requests = match (self.max_model_requests, incoming.max_model_requests) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        Self {
            max_steps: self.max_steps.min(incoming.max_steps.max(1)),
            max_substeps: self.max_substeps.min(incoming.max_substeps.max(1)),
            max_model_requests,
            concurrency: self.concurrency.min(incoming.concurrency.max(1)),
        }
    }
}

/// At-rest target state fingerprint excluding volatile timestamps and pixel bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetStateFingerprint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_hash: Option<String>,
}

impl TargetStateFingerprint {
    pub fn is_empty(&self) -> bool {
        self.computer_hash.is_none()
            && self.browser_hash.is_none()
            && self.terminal_hash.is_none()
    }
}

/// Computes a stable SHA-256 fingerprint over immutable task configuration (caller must exclude
/// `state_dir`, `limits`, and raw secrets).
pub fn compute_config_fingerprint(config_without_limits_or_secrets: &Value) -> String {
    let canonical = canonical_json_string(config_without_limits_or_secrets);
    let digest = Sha256::digest(canonical.as_bytes());
    hex::encode(digest)
}

fn canonical_json_string(val: &Value) -> String {
    match val {
        Value::Object(map) => {
            let mut sorted: BTreeMap<&str, Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.as_str(), v.clone());
            }
            let parts: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_default(),
                        canonical_json_string(&v)
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json_string).collect();
            format!("[{}]", parts.join(","))
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// Single step proposed by the Planner inside a [`TaskPlanProposal`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskPlanStep {
    pub id: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub profile: Option<TaskStepProfile>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub reuse: bool,
    #[serde(default)]
    pub skills: Vec<String>,
}

/// Typed plan proposed by the Planner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskPlanProposal {
    pub steps: Vec<TaskPlanStep>,
    #[serde(default)]
    pub requirements: Vec<String>,
}

/// Persisted execution result of a single step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskStepRecord {
    pub step_id: String,
    pub description: String,
    pub profile: TaskStepProfile,
    pub dependencies: Vec<String>,
    pub skills: Vec<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertain_call_id: Option<String>,
    #[serde(default)]
    pub pending_operation_ids: Vec<String>,
    #[serde(default)]
    pub substeps_used: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<StepCompletionOutput>,
    #[serde(default)]
    pub observations: Vec<StepObservation>,
}

/// Evidence pointer `(step_id, observation_id)` cited by the Assessor.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EvidenceCitation {
    pub step_id: String,
    pub observation_id: String,
}

/// Assessor verdict for a single requirement `r1..rN`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementOutcomeStatus {
    Satisfied,
    Unmet,
    Unknown,
}

/// Per-requirement assessment item proposed by the tool-free Assessor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequirementAssessment {
    pub requirement_id: String,
    #[serde(default)]
    pub requirement: String,
    pub status: RequirementOutcomeStatus,
    #[serde(default)]
    pub evidence: Vec<EvidenceCitation>,
    #[serde(default)]
    pub note: String,
}

/// Final completion assessment proposed by the tool-free Assessor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskAssessmentProposal {
    pub conclusion: String,
    pub outcomes: Vec<RequirementAssessment>,
}

/// Structured feedback returned to the Assessor when evidence/coverage checks fail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssessmentFeedback {
    pub completion_gaps: Vec<String>,
    pub expected_requirement_ids: Vec<String>,
    pub missing_evidence_requirements: Vec<String>,
    pub rejected_citations: Vec<EvidenceCitation>,
    pub eligible_citations: Vec<EvidenceCitation>,
}

/// Result of submitting an assessment to the orchestrator's completion gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum AssessmentVerdict {
    Succeeded {
        final_assessment: TaskAssessmentProposal,
    },
    RequestCorrection {
        attempt: u32,
        feedback: AssessmentFeedback,
    },
    RestoredDroppedSteps {
        restored_step_ids: Vec<String>,
    },
    NeedsReplan {
        reason: String,
    },
    EvidenceInvalid {
        state: TaskLifecycleState,
        feedback: AssessmentFeedback,
    },
}

/// Human input / approval / recovery request persisted with the task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskHumanRequest {
    pub request_id: String,
    pub kind: String,
    pub question: String,
    pub plan_generation: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<String>,
    pub created_at_ms: i64,
}

/// Structured audit event appended to a task record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskAuditEvent {
    pub seq: u64,
    pub kind: String,
    pub payload: Value,
    pub timestamp_ms: i64,
}

/// Full durable task checkpoint stored in `FabushiStateDb`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DurableTaskRecord {
    pub task_id: String,
    pub query: String,
    pub mode: TaskExecutionMode,
    pub status: TaskLifecycleState,
    pub revision: u64,
    pub plan_generation: String,
    pub config_fingerprint: String,
    pub limits: TaskBudgetLimits,
    pub used_requests: u32,
    pub attempted_steps: u32,
    pub approve_tools: bool,
    pub require_reapproval: bool,
    pub unattended: bool,
    pub unattended_recoveries: u32,
    pub evidence_recovery_used: bool,
    pub assessment_corrections: u32,
    #[serde(default)]
    pub requirements: Vec<String>,
    #[serde(default)]
    pub active_plan: Vec<TaskPlanStep>,
    #[serde(default)]
    pub step_definitions: BTreeMap<String, TaskPlanStep>,
    #[serde(default)]
    pub step_results: BTreeMap<String, TaskStepRecord>,
    #[serde(default)]
    pub in_flight_steps: Vec<String>,
    #[serde(default)]
    pub reviewed_interruptions: BTreeSet<String>,
    #[serde(default)]
    pub target_fingerprint: TargetStateFingerprint,
    #[serde(default)]
    pub requests: Vec<TaskHumanRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assessment_feedback: Option<AssessmentFeedback>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_assessment: Option<TaskAssessmentProposal>,
    #[serde(default)]
    pub events: Vec<TaskAuditEvent>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Errors emitted by [`FabushiTaskOrchestrator`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TaskOrchestratorError {
    #[error("task `{task_id}` already exists")]
    AlreadyExists { task_id: String },
    #[error("task `{task_id}` not found")]
    NotFound { task_id: String },
    #[error("task `{task_id}` is in terminal state `{state:?}` and cannot be modified")]
    TerminalTask {
        task_id: String,
        state: TaskLifecycleState,
    },
    #[error("invalid transition from `{from:?}` to `{to:?}`")]
    InvalidTransition {
        from: TaskLifecycleState,
        to: TaskLifecycleState,
    },
    #[error("configuration_changed: task config fingerprint mismatch on resume")]
    ConfigurationChanged,
    #[error("invalid plan ({code}): {message}")]
    InvalidPlan { code: String, message: String },
    #[error("budget_exceeded ({dimension}): {message}")]
    BudgetExceeded { dimension: String, message: String },
    #[error("pending control or human request `{request_id}` blocks operation")]
    PendingRequest { request_id: String },
    #[error("request `{request_id}` not found or already resolved")]
    InvalidRequest { request_id: String },
    #[error("recovery_required: {reason}")]
    RecoveryRequired { reason: String },
    #[error("whiteboard error: {0}")]
    Whiteboard(#[from] WhiteboardError),
    #[error("storage error: {0}")]
    Storage(String),
}

impl From<StorageError> for TaskOrchestratorError {
    fn from(err: StorageError) -> Self {
        Self::Storage(err.to_string())
    }
}

/// Input parameters for starting a new durable orchestrated task.
#[derive(Debug, Clone)]
pub struct StartTaskRequest {
    pub task_id: Option<String>,
    pub query: String,
    pub mode: TaskExecutionMode,
    pub config_fingerprint: String,
    pub limits: TaskBudgetLimits,
    pub approve_tools: bool,
    pub unattended: bool,
}

