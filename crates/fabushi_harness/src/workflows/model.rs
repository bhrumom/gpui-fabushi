//! Four-primitive durable workflow schema (`Trigger`, `Run`, `AiStep`, `Approval`)
//! designed for zero-token deterministic execution across desktop, server, and mobile.

use std::collections::BTreeMap;

use bot_browser::script_app::AutomationScriptApp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::workflows::browser_bridge::ExecutionSurface;

/// Canonical runtime identifier emitted on every [`WorkflowRunReport`] produced by Fabushi.
pub const FABUSHI_INTERNAL_RUNTIME: &str = "fabushi_internal";

/// Execution mode governing whether a workflow is strictly zero-token or permits AI nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowExecutionMode {
    ZeroTokenScript,
    #[default]
    ZeroTokenWorkflow,
    HybridWorkflow,
    AiPrompt,
}

impl WorkflowExecutionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ZeroTokenScript => "zero_token_script",
            Self::ZeroTokenWorkflow => "zero_token_workflow",
            Self::HybridWorkflow => "hybrid_workflow",
            Self::AiPrompt => "ai_prompt",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "zero_token_script" | "script" | "pure_script" => Some(Self::ZeroTokenScript),
            "zero_token_workflow" | "workflow" | "pure_workflow" => Some(Self::ZeroTokenWorkflow),
            "hybrid_workflow" | "hybrid" => Some(Self::HybridWorkflow),
            "ai_prompt" | "prompt" | "ai" => Some(Self::AiPrompt),
            _ => None,
        }
    }

    pub fn is_strictly_zero_token(self) -> bool {
        matches!(self, Self::ZeroTokenScript | Self::ZeroTokenWorkflow)
    }
}

/// Per-node error handling policy when all retry attempts fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeErrorPolicy {
    #[default]
    Fail,
    Continue,
    PauseForHuman,
}

/// Top-level durable workflow definition (Plan B: minimal macro-topology + deterministic blocks).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DurableWorkflow {
    pub workflow_id: String,
    pub name: String,
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub description: String,
    /// Ordered macro-nodes in the workflow. Branching/skipping is controlled by `when` predicates.
    pub nodes: Vec<FlowNode>,
    #[serde(default)]
    pub self_heal: SelfHealPolicy,
}

fn default_version() -> u32 {
    1
}

/// Single macro-node in a [`DurableWorkflow`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowNode {
    pub id: String,
    pub title: String,
    pub kind: FlowNodeKind,
    /// Optional zero-token guard predicate; when `false`, the node is cleanly `Skipped`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<PredicateExpr>,
    /// Optional explicit upstream node IDs validated acyclic by `workflows::validator`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// Maximum automatic retries after an initial node execution failure (`0` = no retries).
    #[serde(default)]
    pub retry_max: u32,
    /// Delay in milliseconds between retry attempts.
    #[serde(default)]
    pub retry_backoff_ms: u64,
    /// Optional per-node execution wall-clock timeout in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Action taken when this node fails after exhausting retries.
    #[serde(default)]
    pub on_error: NodeErrorPolicy,
}

impl FlowNode {
    /// Creates a new [`FlowNode`] with default reliability settings (`Fail`, 0 retries).
    pub fn new(id: impl Into<String>, title: impl Into<String>, kind: FlowNodeKind) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            kind,
            when: None,
            depends_on: Vec::new(),
            retry_max: 0,
            retry_backoff_ms: 0,
            timeout_ms: None,
            on_error: NodeErrorPolicy::Fail,
        }
    }
}

/// The 4 core primitives replacing n8n's sprawling node catalog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FlowNodeKind {
    /// Entry trigger metadata (schedule, webhook, telegram, github, file-watch, manual).
    Trigger {
        source: String,
    },
    /// Zero-token deterministic execution block (sequential micro-ops with KV, HTTP, MCP, Browser, Script).
    Run {
        ops: Vec<RunOp>,
        #[serde(default = "default_max_loop_items")]
        max_loop_items: usize,
    },
    /// Optional AI reasoning step (only invoked when fuzzy semantics are genuinely needed).
    AiStep {
        prompt_template: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default)]
        max_tokens: Option<u32>,
    },
    /// Human-in-the-loop approval gate persisted durably until approved or rejected.
    Approval {
        reason_template: String,
    },
}

fn default_max_loop_items() -> usize {
    256
}

impl FlowNodeKind {
    pub fn is_zero_token(&self) -> bool {
        !matches!(self, Self::AiStep { .. })
    }

    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Trigger { .. } => "trigger",
            Self::Run { .. } => "run",
            Self::AiStep { .. } => "ai_step",
            Self::Approval { .. } => "approval",
        }
    }
}

/// Deterministic zero-token micro-operations executed inside a [`FlowNodeKind::Run`] block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RunOp {
    /// Direct invocation of any registered `FabushiToolCatalog` or MCP tool (0 LLM tokens).
    ToolCall {
        tool_name: String,
        #[serde(default)]
        args: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    /// Safe HTTP request via `SafeHttpClient` + `SecretStore` (0 LLM tokens).
    HttpFetch {
        method: String,
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    /// Pure JSON transformation / template projection.
    Transform {
        value: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    /// Reads a persistent workflow-scoped KV entry from `FabushiStateDb`.
    KvGet {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<Value>,
        output_key: String,
    },
    /// Writes a persistent workflow-scoped KV entry to `FabushiStateDb`.
    KvSet {
        key: String,
        value: Value,
    },
    /// Filters an array of items by `id_path` against a persistent KV seen-set, returning only unseen items
    /// and atomically recording their IDs so subsequent runs never duplicate notifications.
    KvDedupe {
        items_expr: String,
        id_path: String,
        state_key: String,
        #[serde(default = "default_max_seen_ids")]
        max_seen: usize,
        output_key: String,
    },
    /// Deterministic loop over an array expression (bounded by `max_loop_items`).
    ForEach {
        items_expr: String,
        body: Vec<RunOp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    /// Deterministic browser automation delegating to `bot-browser` (`AutomationScriptApp`),
    /// with automatic desktop/remote/mobile-webview routing and `HumanCheckpoint` pause/resume.
    BrowserScript {
        app: AutomationScriptApp,
        #[serde(default)]
        params: BTreeMap<String, String>,
        #[serde(default)]
        route: BrowserExecutionTarget,
        #[serde(default)]
        has_http_fallback: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_namespace: Option<String>,
        #[serde(default = "default_true")]
        auto_checkpoint_on_protected_page: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    /// Durable sleep: checkpoints state and yields `Paused` with `resume_after_ms`.
    Sleep {
        duration_ms: u64,
    },
    /// Direct zero-token execution of a local or managed-inline Python / Shell / Node script
    /// inside `fabushi_harness::security::sandbox::SupervisedChild` (0 LLM tokens).
    ShellScript {
        #[serde(default)]
        program: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interpreter: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inline_script: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_secs: Option<u64>,
        #[serde(default)]
        allow_workspace_write: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_key: Option<String>,
    },
    /// Durable external event wait (e.g., webhook callback or Telegram button press).
    WaitEvent {
        event_key: String,
    },
}

fn default_max_seen_ids() -> usize {
    1_000
}

/// Pure-Rust zero-token boolean predicate for conditional branching without LLM calls.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmp", rename_all = "snake_case")]
pub enum PredicateExpr {
    Eq { left: Value, right: Value },
    Ne { left: Value, right: Value },
    Gt { left: Value, right: Value },
    Lt { left: Value, right: Value },
    Contains { haystack: Value, needle: Value },
    NonEmpty { value: Value },
    Exists { path: String },
    And { terms: Vec<PredicateExpr> },
    Or { terms: Vec<PredicateExpr> },
    Not { inner: Box<PredicateExpr> },
}

/// Requested browser execution target for cross-device web automation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserExecutionTarget {
    #[default]
    Auto,
    DesktopLocal,
    RemoteDesktop,
    MobileWebView,
    HttpDistilled,
}

/// Zero-Token First, AI-on-Failure self-healing configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SelfHealPolicy {
    #[serde(default)]
    pub enabled: bool,
    /// When `true` (default), proposed script/node patches are NEVER auto-applied without approval.
    #[serde(default = "default_true")]
    pub require_approval: bool,
    #[serde(default = "default_max_heal_attempts")]
    pub max_attempts: u32,
}

fn default_true() -> bool {
    true
}

fn default_max_heal_attempts() -> u32 {
    2
}

/// Structured takeover request emitted when a browser automation hits a `HumanCheckpoint`
/// (login, payment, or CAPTCHA) so Desktop or Mobile/Telegram clients can take over interactively.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeoverRequest {
    pub run_id: String,
    pub node_id: String,
    pub reason: String,
    pub page_url: Option<String>,
    pub remote_stream_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_index: Option<usize>,
}

/// Gated patch proposal produced by `AiSelfHealDriver` when a zero-token node fails.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelfHealPatchProposal {
    pub proposal_id: String,
    pub workflow_id: String,
    pub failed_node_id: String,
    pub error_summary: String,
    pub rationale: String,
    pub patched_node: FlowNode,
    pub requires_approval: bool,
    pub llm_tokens_used: u64,
}

/// Durable lifecycle status of a workflow run persisted in `FabushiStateDb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowRunStatus {
    Running,
    PausedForApproval,
    PausedForTakeover,
    PausedForSleep,
    PausedForEvent,
    Completed,
    Failed,
    InterruptedRecovered,
    Cancelled,
}

impl WorkflowRunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::PausedForApproval => "paused_for_approval",
            Self::PausedForTakeover => "paused_for_takeover",
            Self::PausedForSleep => "paused_for_sleep",
            Self::PausedForEvent => "paused_for_event",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::InterruptedRecovered => "interrupted_recovered",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_paused(self) -> bool {
        matches!(
            self,
            Self::PausedForApproval
                | Self::PausedForTakeover
                | Self::PausedForSleep
                | Self::PausedForEvent
        )
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "running" => Self::Running,
            "paused_for_approval" => Self::PausedForApproval,
            "paused_for_takeover" => Self::PausedForTakeover,
            "paused_for_sleep" => Self::PausedForSleep,
            "paused_for_event" => Self::PausedForEvent,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "interrupted_recovered" => Self::InterruptedRecovered,
            "cancelled" => Self::Cancelled,
            _ => Self::Failed,
        }
    }
}

/// Options controlling a single [`crate::workflows::DurableWorkflowEngine`] run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRunOptions {
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default = "default_trigger_source")]
    pub trigger_source: String,
    #[serde(default)]
    pub inputs: Value,
    #[serde(default)]
    pub surface: ExecutionSurface,
    /// When `true`, guarantees `llm_tokens_used == 0` by refusing any `AiStep` or AI self-heal call.
    #[serde(default)]
    pub strict_zero_token: bool,
}

impl Default for WorkflowRunOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            trigger_source: default_trigger_source(),
            inputs: Value::Null,
            surface: ExecutionSurface::Desktop,
            strict_zero_token: false,
        }
    }
}

fn default_trigger_source() -> String {
    "manual".to_string()
}

fn default_runtime_name() -> String {
    FABUSHI_INTERNAL_RUNTIME.to_string()
}

/// Decision supplied when resuming a paused workflow run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ResumeDecision {
    Approve {
        #[serde(default)]
        payload: Value,
    },
    Reject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    TakeoverCompleted {
        #[serde(default)]
        payload: Value,
        /// Optional browser step index to continue from inside the paused node.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume_step_index: Option<usize>,
    },
    EventReceived {
        #[serde(default)]
        payload: Value,
    },
    SleepElapsed,
}

/// Detailed per-node execution audit trace stored in [`WorkflowRunState`] and [`WorkflowRunReport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeExecutionTrace {
    pub node_id: String,
    pub node_kind: String,
    pub status: String,
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
    pub duration_ms: u64,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub llm_tokens_used: u64,
}

/// Persisted checkpoint record for crash-safe & pause/resume durable execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRunState {
    pub run_id: String,
    pub workflow_id: String,
    pub status: WorkflowRunStatus,
    pub trigger_payload: Value,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default = "default_trigger_source")]
    pub trigger_source: String,
    #[serde(default)]
    pub strict_zero_token: bool,
    pub next_node_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_browser_step_index: Option<usize>,
    pub step_outputs: BTreeMap<String, Value>,
    pub skipped_nodes: Vec<String>,
    #[serde(default)]
    pub traces: Vec<NodeExecutionTrace>,
    pub llm_tokens_used: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_takeover: Option<TakeoverRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_approval_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_event_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_after_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_heal_proposal: Option<SelfHealPatchProposal>,
    #[serde(default)]
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    pub updated_at_ms: i64,
}

/// Final or paused execution report returned by [`crate::workflows::DurableWorkflowEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRunReport {
    pub run_id: String,
    pub workflow_id: String,
    #[serde(default = "default_runtime_name")]
    pub runtime: String,
    pub status: WorkflowRunStatus,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default = "default_trigger_source")]
    pub trigger_source: String,
    pub llm_tokens_used: u64,
    pub steps_executed: usize,
    pub steps_skipped: usize,
    pub steps_replayed_from_checkpoint: usize,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    pub duration_ms: u64,
    pub step_outputs: BTreeMap<String, Value>,
    #[serde(default)]
    pub traces: Vec<NodeExecutionTrace>,
    pub pending_takeover: Option<TakeoverRequest>,
    pub pending_approval_reason: Option<String>,
    pub pending_event_key: Option<String>,
    pub resume_after_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at_ms: Option<i64>,
    pub error: Option<String>,
    pub self_heal_proposal: Option<SelfHealPatchProposal>,
}

impl DurableWorkflow {
    /// Convenience builder creating a 2-node zero-token workflow (`Trigger -> Run(ShellScript)`)
    /// for running a local Python/Shell script directly without invoking any LLM.
    pub fn single_script(
        workflow_id: impl Into<String>,
        name: impl Into<String>,
        source: impl Into<String>,
        program: impl Into<String>,
        args: Vec<String>,
        cwd: Option<String>,
        env: BTreeMap<String, String>,
        timeout_secs: Option<u64>,
    ) -> Self {
        let name_str = name.into();
        Self {
            workflow_id: workflow_id.into(),
            name: name_str.clone(),
            version: 1,
            description: format!("Zero-token script workflow: {name_str}"),
            nodes: vec![
                FlowNode::new(
                    "trigger",
                    "Trigger",
                    FlowNodeKind::Trigger {
                        source: source.into(),
                    },
                ),
                FlowNode::new(
                    "run_script",
                    name_str,
                    FlowNodeKind::Run {
                        ops: vec![RunOp::ShellScript {
                            program: program.into(),
                            args,
                            interpreter: None,
                            inline_script: None,
                            cwd,
                            env,
                            timeout_secs,
                            allow_workspace_write: true,
                            output_key: Some("script".to_string()),
                        }],
                        max_loop_items: 64,
                    },
                ),
            ],
            self_heal: SelfHealPolicy::default(),
        }
    }

    /// Convenience builder creating a 2-node zero-token workflow storing an inline script
    /// (`sh`, `bash`, `python3`, `node`) materialized inside Fabushi's managed workflow directory.
    pub fn inline_script(
        workflow_id: impl Into<String>,
        name: impl Into<String>,
        source: impl Into<String>,
        interpreter: impl Into<String>,
        inline_script: impl Into<String>,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        timeout_secs: Option<u64>,
    ) -> Self {
        let name_str = name.into();
        let interp = interpreter.into();
        Self {
            workflow_id: workflow_id.into(),
            name: name_str.clone(),
            version: 1,
            description: format!("Zero-token managed inline script workflow: {name_str}"),
            nodes: vec![
                FlowNode::new(
                    "trigger",
                    "Trigger",
                    FlowNodeKind::Trigger {
                        source: source.into(),
                    },
                ),
                FlowNode::new(
                    "run_script",
                    name_str,
                    FlowNodeKind::Run {
                        ops: vec![RunOp::ShellScript {
                            program: interp.clone(),
                            args,
                            interpreter: Some(interp),
                            inline_script: Some(inline_script.into()),
                            cwd: None,
                            env,
                            timeout_secs,
                            allow_workspace_write: true,
                            output_key: Some("script".to_string()),
                        }],
                        max_loop_items: 64,
                    },
                ),
            ],
            self_heal: SelfHealPolicy::default(),
        }
    }

    /// Convenience builder creating a 2-node zero-token browser automation workflow
    /// (`Trigger -> Run(BrowserScript)`) with persistent session cookies and protected-page checkpointing.
    pub fn browser_script(
        workflow_id: impl Into<String>,
        name: impl Into<String>,
        source: impl Into<String>,
        app: AutomationScriptApp,
        params: BTreeMap<String, String>,
        session_namespace: Option<String>,
    ) -> Self {
        let wf_id = workflow_id.into();
        let name_str = name.into();
        let ns = session_namespace.or_else(|| Some(format!("wf:{wf_id}")));
        Self {
            workflow_id: wf_id,
            name: name_str.clone(),
            version: 1,
            description: format!("Zero-token browser script workflow: {name_str}"),
            nodes: vec![
                FlowNode::new(
                    "trigger",
                    "Trigger",
                    FlowNodeKind::Trigger {
                        source: source.into(),
                    },
                ),
                FlowNode::new(
                    "run_browser",
                    name_str,
                    FlowNodeKind::Run {
                        ops: vec![RunOp::BrowserScript {
                            app,
                            params,
                            route: BrowserExecutionTarget::Auto,
                            has_http_fallback: false,
                            session_namespace: ns,
                            auto_checkpoint_on_protected_page: true,
                            output_key: Some("browser".to_string()),
                        }],
                        max_loop_items: 64,
                    },
                ),
            ],
            self_heal: SelfHealPolicy::default(),
        }
    }
}
