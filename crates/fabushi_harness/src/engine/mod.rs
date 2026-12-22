//! Unified Fabushi Agent Engine (`FabushiAgentEngine`) and DAG multi-agent orchestration.
//!
//! Combines:
//! - `opencode_core` state machines & streaming (`Attempt`, `SessionRunState`, `QueueMachine`,
//!   `LineReveal`, `TurnTpsCalculator`).
//! - Two-tier progressive [`crate::tools::catalog::FabushiToolCatalog`] dynamic on-demand schema
//!   discovery (`tool_search` -> `tool_describe` -> hydrate -> `tool_call`).
//! - Isolated [`crate::workspace::WorkspaceLease`] enforcement (`ReadOnlyInherit` for read-only
//!   tasks, `GitWorktree` / `TempSandbox` for write/orchestration tasks).
//! - Acyclic DAG dependency scheduler with typed [`dag::AgentMailbox`] and monotonic
//!   `consumer_generation` fencing rejecting stale zombie-worker writes.

pub mod dag;
mod dag_runner;
pub mod p0;
pub mod runner;
mod session;
mod task_assessor;
pub mod task_compaction;
pub mod task_orchestrator;
pub mod task_types;
pub mod task_whiteboard;

#[cfg(test)]
mod tests_task_orchestrator;

pub use dag::{
    AgentMailbox, DagError, DagExecutionPlan, DagTaskNode, DagTaskSpec, DagTaskStatus,
    MailboxMessage, MailboxMessageKind,
};
pub use runner::{
    DagRunReport, DagWorkerContext, DagWorkerExecutor, EngineError, FabushiAgentEngine,
    SessionTurnContext, ToolDispatchOutcome, ToolExecutor,
};
pub use task_compaction::{
    CompactionMessage, CompactionMessageRole, CompactionOutcome, CompactionPolicy,
    ContextCompactor, RecallContextPage, estimate_transcript_tokens, find_safe_compaction_cut,
    is_valid_archive_id, prune_old_images, recall_context_archive, total_transcript_image_bytes,
    validate_compaction_summary,
};
pub use task_orchestrator::{
    AssessmentFeedback, AssessmentVerdict, DEFAULT_TASK_CONCURRENCY, DEFAULT_TASK_MAX_STEPS,
    DEFAULT_TASK_MAX_SUBSTEPS, DurableTaskRecord, EvidenceCitation, ExecutionResourceLock,
    FabushiTaskOrchestrator, LOW_BUDGET_FRACTION, MAX_ASSESSMENT_CORRECTIONS,
    MAX_PLAN_STEP_SKILLS, MAX_UNATTENDED_RECOVERIES, RequirementAssessment,
    RequirementOutcomeStatus, StartTaskRequest, TASK_ORCH_KV_PREFIX, TargetStateFingerprint,
    TaskAssessmentProposal, TaskAuditEvent, TaskBudgetLimits, TaskExecutionMode,
    TaskHumanRequest, TaskLifecycleState, TaskOrchestratorError, TaskPlanProposal, TaskPlanStep,
    TaskStepProfile, TaskStepRecord, compute_config_fingerprint,
};
pub use task_whiteboard::{
    COMPACTION_IMAGE_PLACEHOLDER, COMPACTION_REQUIRED_SECTIONS, COMPACTION_TOKENS_PER_MEDIA,
    DEFAULT_COMPACTION_OUTPUT_RESERVE, MAX_COMPACTION_IMAGE_BYTES,
    MAX_COMPACTION_SUMMARY_FAILURES, NON_EVIDENCE_TOOLS, RenderedObservation,
    RenderedWhiteboardEntry, StepCompletionOutput, StepDetailsPage, StepObservation,
    WHITEBOARD_BRIEF_ARGS_CHARS, WHITEBOARD_BRIEF_CHARS, WHITEBOARD_EVIDENCE_CHARS,
    WHITEBOARD_PAGE_CHARS, WHITEBOARD_TAIL_OBSERVATIONS, WhiteboardError, WhiteboardRole,
    WhiteboardStepRecord, compute_transitive_dependencies, is_non_evidence_tool,
    read_step_details, redact_observation_arguments, render_whiteboard_for_role,
    truncate_with_omission_note,
};
