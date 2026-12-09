#![forbid(unsafe_code)]

//! Zero-Token Durable Workflow Engine (Plan B: Minimal 4-Primitive Topology + Durable Execution).
//!
//! Replaces sprawling fixed node catalogs with 4 composable primitives (`Trigger`, `Run`, `AiStep`,
//! `Approval`) backed by:
//! - Direct zero-token invocation of `FabushiToolCatalog` & MCP tools (`ToolExecutor`)
//! - Managed internal script storage (`0600` atomic materialization, safe `PATH` hydration,
//!   isolated workdir, sandboxed `SupervisedChild` execution)
//! - Fail-closed validation (DAG acyclicity, cron+IANA timezone, zero-token purity, forbidden
//!   external OS schedulers such as `launchctl`/`crontab`/`schtasks`/`systemd`)
//! - SQLite-backed workflow catalog (`WorkflowRegistry`), cross-run KV state, and indexed
//!   `workflow_runs` checkpoints (`FabushiStateDb`) with startup crash recovery
//! - Cross-device browser automation routing (`DesktopLocal`, `RemoteDesktop`, `MobileWebView`,
//!   `HttpDistilled`) with interactive Desktop/Mobile/Telegram `HumanCheckpoint` takeover
//! - Unified high-level [`FabushiWorkflowService`] facade with reactive [`crate::scheduler::FabushiScheduler`].

pub mod backends;
pub mod browser_bridge;
mod builders;
pub mod computer_bridge;
pub mod distill;
pub mod durable;
pub mod dynamic_backends;
pub mod expr;
pub mod model;
mod ops;
pub mod runtime;
pub mod scheduler_bridge;
pub mod script_store;
pub mod service;
pub mod service_types;
pub mod store;
mod trace;
pub mod validator;

#[cfg(test)]
mod chaos_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_service;
#[cfg(test)]
mod tests_v234;

pub use backends::{BotBrowserWorkflowBackend, SafeWorkflowHttpClient, VaultWorkflowSecretResolver};
pub use browser_bridge::{
    BrowserRouteError, BrowserRunOutcome, BrowserRunRequest, ExecutionSurface,
    ResolvedBrowserRoute, WorkflowBrowserBackend, select_browser_route,
};
pub use computer_bridge::{
    COMPUTER_SCRIPT_SCHEMA_VERSION, ComputerParameter, ComputerRunOutcome, ComputerRunRequest,
    ComputerScriptApp, ComputerStep, ComputerWorkflowStatus, WorkflowComputerBackend,
    resolve_computer_param_template,
};
pub use distill::{
    DistillAutomationRequest, DistillSegment, DistilledWorkflowArtifact,
    distill_computer_steps_to_app, distill_zero_token_workflow,
};
pub use durable::{WorkflowBootRecoveryReport, WorkflowStateStore};
pub use expr::{
    EvalContext, ResolvedValue, eval_predicate, extract_path, navigate_json,
    redact_secrets_in_str, redact_secrets_in_value, resolve_template, resolve_value,
};
pub use model::{
    BrowserExecutionTarget, DurableWorkflow, FABUSHI_INTERNAL_RUNTIME, FlowNode, FlowNodeKind,
    NodeErrorPolicy, NodeExecutionTrace, PredicateExpr, ResumeDecision, RunOp,
    SelfHealPatchProposal, SelfHealPolicy, TakeoverRequest, WorkflowExecutionMode,
    WorkflowRunOptions, WorkflowRunReport, WorkflowRunState, WorkflowRunStatus,
};
pub use runtime::{
    AiStepOutcome, AiStepRequest, DurableWorkflowEngine, WorkflowAiDriver, WorkflowEngineError,
    WorkflowHttpClient, WorkflowSecretResolver,
};
pub use scheduler_bridge::{
    RegistryWorkflowJobPayload, ScheduledWorkflowPayload, WorkflowSchedulerAdapter,
};
pub use script_store::{
    PreparedScriptExec, build_safe_script_path, cleanup_workflow_dir,
    ensure_workflow_screenshot_dir, ensure_workflow_workdir, materialize_inline_script,
    prepare_script_execution, resolve_program_in_path, validate_managed_segment,
    workflow_scripts_dir,
};
pub use service::{
    CreateWorkflowInput, FabushiWorkflowService, QuickBrowserWorkflowRequest,
    QuickComputerWorkflowRequest, QuickScriptWorkflowRequest, UpdateWorkflowInput,
    WorkflowEventSink, WorkflowRuntimeEvent, WorkflowServiceError, summarize_workflow_report,
};
pub use store::{WorkflowRecord, WorkflowRegistry};
pub use validator::{
    ValidationIssue, ValidationReport, detect_external_scheduler_command, validate_workflow,
};
