//! Unified Fabushi Agent Engine (`FabushiAgentEngine`) coordinating `opencode_core`
//! state machines, progressive two-tier `FabushiToolCatalog`, isolated `WorkspaceLease`
//! execution, and generation-fenced DAG multi-agent orchestration.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use thiserror::Error;

use crate::engine::dag::{
    AgentMailbox, DagError, DagTaskNode, DagTaskStatus, MailboxMessage,
};
use crate::engine::p0::{bounded_diag_snippet, format_actionable_error, json_type_name};
pub use crate::engine::session::SessionTurnContext;
use crate::runtime_core::{RunSignals, SessionRunState, Ticket};
use crate::security::approval::{ApprovalCheckResult, ApprovalLedger, sanitize_tool_arguments};
use crate::security::capability::{CapabilityError, CapabilityToken};
use crate::tools::catalog::{
    FabushiToolCatalog, META_TOOL_CALL, META_TOOL_DESCRIBE, META_TOOL_SEARCH, ToolPromptPayload,
};
use crate::workspace::{WorkspaceError, WorkspaceLease};

/// Errors produced by [`FabushiAgentEngine`].
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("DAG orchestration error: {0}")]
    Dag(#[from] DagError),
    #[error("workspace isolation error: {0}")]
    Workspace(#[from] WorkspaceError),
    #[error("capability attenuation error: {0}")]
    Capability(#[from] CapabilityError),
    #[error(
        "tool `{name}` is not registered in FabushiToolCatalog. Fix: call `tool_search` with {{\"query\": \"<keywords>\"}} to discover available tools, then `tool_describe` before invoking"
    )]
    UnknownTool { name: String },
    #[error(
        "tool `{name}` requires user approval (args_sha256={args_sha256}): {reason}. Fix: obtain explicit user approval bound to args_sha256 `{args_sha256}` before retrying"
    )]
    ApprovalRequired {
        name: String,
        args_sha256: String,
        reason: String,
    },
    #[error("tool `{name}` execution failed: {reason}")]
    ToolExecutionFailed { name: String, reason: String },
    #[error("invalid arguments for `{name}`: {reason}")]
    InvalidMetaToolArgs { name: String, reason: String },
}

impl EngineError {
    /// Stable machine-readable error code for 3 AM P0 log correlation and API envelopes.
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::Dag(_) => "engine_dag_error",
            Self::Workspace(_) => "engine_workspace_error",
            Self::Capability(_) => "engine_capability_error",
            Self::UnknownTool { .. } => "engine_unknown_tool",
            Self::ApprovalRequired { .. } => "engine_approval_required",
            Self::ToolExecutionFailed { .. } => "engine_tool_execution_failed",
            Self::InvalidMetaToolArgs { .. } => "engine_invalid_arguments",
        }
    }
}

/// Async handler executing non-meta registered tools after sanitization and approval checks.
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    async fn execute(
        &self,
        session_id: &str,
        tool_name: &str,
        args: Value,
    ) -> Result<Value, String>;
}

/// Outcome of dispatching a tool call (either a progressive meta-tool or a concrete tool).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDispatchOutcome {
    pub tool_name: String,
    pub result: Value,
    pub stripped_trust_fields: Vec<String>,
    pub hydrated_tool: Option<String>,
}

/// Isolated execution context handed to each real DAG worker.
pub struct DagWorkerContext {
    pub run_id: String,
    pub task: DagTaskNode,
    pub consumer_generation: u64,
    pub capability: CapabilityToken,
    pub workspace_lease: WorkspaceLease,
    pub dependency_outputs: BTreeMap<String, Value>,
}

/// Real async worker executor invoked per DAG node inside its own [`WorkspaceLease`].
#[async_trait]
pub trait DagWorkerExecutor: Send + Sync + 'static {
    async fn execute_node(&self, ctx: &DagWorkerContext) -> Result<Value, String>;
}

/// Final summary of a completed or cancelled DAG run.
#[derive(Debug, Clone)]
pub struct DagRunReport {
    pub run_id: String,
    pub consumer_generation: u64,
    pub node_statuses: BTreeMap<String, DagTaskStatus>,
    pub node_outputs: BTreeMap<String, Value>,
    pub node_errors: BTreeMap<String, String>,
    pub mailbox_messages: Vec<MailboxMessage>,
}

const MAX_TRACKED_SESSIONS: usize = 1_024;

/// Unified Fabushi Agent Engine coordinating sessions, progressive tool discovery,
/// security approvals, and isolated DAG multi-agent runs.
pub struct FabushiAgentEngine {
    catalog: Mutex<FabushiToolCatalog>,
    approvals: Arc<ApprovalLedger>,
    sessions: Mutex<HashMap<String, (u64, SessionTurnContext)>>,
    session_seq: AtomicU64,
    pub(super) mailbox: Arc<AgentMailbox>,
    pub(super) worktrees_root: PathBuf,
}

impl FabushiAgentEngine {
    pub fn new(
        catalog: FabushiToolCatalog,
        approvals: Arc<ApprovalLedger>,
        worktrees_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            catalog: Mutex::new(catalog),
            approvals,
            sessions: Mutex::new(HashMap::new()),
            session_seq: AtomicU64::new(1),
            mailbox: Arc::new(AgentMailbox::new()),
            worktrees_root: worktrees_root.into(),
        }
    }

    pub fn approvals(&self) -> &Arc<ApprovalLedger> {
        &self.approvals
    }

    pub fn mailbox(&self) -> &Arc<AgentMailbox> {
        &self.mailbox
    }

    /// Executes a closure against the session's [`SessionTurnContext`], creating it if absent
    /// and evicting the oldest idle session when `MAX_TRACKED_SESSIONS` is reached.
    pub fn with_session<R, F>(&self, session_id: &str, f: F) -> R
    where
        F: FnOnce(&mut SessionTurnContext) -> R,
    {
        let seq = self.session_seq.fetch_add(1, Ordering::Relaxed);
        let mut sessions = self.sessions.lock();
        if !sessions.contains_key(session_id) && sessions.len() >= MAX_TRACKED_SESSIONS {
            let victim = sessions
                .iter()
                .filter(|(_, (_, ctx))| matches!(ctx.fence.state(), SessionRunState::Idle))
                .min_by_key(|(_, (ts, _))| *ts)
                .or_else(|| sessions.iter().min_by_key(|(_, (ts, _))| *ts))
                .map(|(k, _)| k.clone());
            if let Some(k) = victim {
                sessions.remove(&k);
            }
        }
        let entry = sessions
            .entry(session_id.to_string())
            .or_insert_with(|| (seq, SessionTurnContext::new(session_id)));
        entry.0 = seq;
        f(&mut entry.1)
    }

    /// Starts a fenced turn using `opencode_core::AttemptCounter` + `SessionRunState`.
    pub fn start_session_turn(
        &self,
        session_id: &str,
        signals: RunSignals,
    ) -> Ticket<&'static str> {
        self.with_session(session_id, |ctx| ctx.fence.start_turn(signals))
    }

    /// Stops an active turn and invalidates all outstanding tickets for `session_id`.
    pub fn stop_session_turn(&self, session_id: &str, now_ms: u64) -> bool {
        self.with_session(session_id, |ctx| ctx.fence.request_stop(now_ms))
    }

    /// Returns the authoritative [`SessionRunState`] for `session_id` without mutating state.
    pub fn session_state(&self, session_id: &str) -> SessionRunState {
        self.sessions
            .lock()
            .get(session_id)
            .map(|(_, ctx)| ctx.fence.state().clone())
            .unwrap_or(SessionRunState::Idle)
    }

    /// Builds the progressive two-tier prompt payload for `session_id` without mutating state.
    pub fn build_session_tool_payload(&self, session_id: &str) -> ToolPromptPayload {
        let (scenes, hydrated) = {
            let sessions = self.sessions.lock();
            match sessions.get(session_id) {
                Some((_, ctx)) => (
                    ctx.active_scenes.iter().cloned().collect::<Vec<_>>(),
                    ctx.hydrated_tools.clone(),
                ),
                None => (Vec::new(), HashSet::new()),
            }
        };
        let scene_refs: Vec<&str> = scenes.iter().map(String::as_str).collect();
        self.catalog
            .lock()
            .build_prompt_payload(&scene_refs, &hydrated)
    }

    /// Dispatches a tool call with progressive discovery support:
    /// - `tool_search`: BM25 searches deferred catalog.
    /// - `tool_describe`: retrieves full JSON schema and hydrates the tool for subsequent turns.
    /// - `tool_call` or direct tool: sanitizes untrusted args, enforces [`ApprovalLedger`],
    ///   and invokes `executor`.
    pub async fn dispatch_tool_call(
        &self,
        session_id: &str,
        tool_name: &str,
        raw_args: &Value,
        require_approval_for_tool: bool,
        executor: &dyn ToolExecutor,
    ) -> Result<ToolDispatchOutcome, EngineError> {
        let started = Instant::now();
        let session_clean = session_id.trim();
        let tool_clean = tool_name.trim();
        if session_clean.is_empty() {
            return Err(EngineError::InvalidMetaToolArgs {
                name: tool_clean.to_string(),
                reason: format_actionable_error(
                    "dispatch_tool_call rejected",
                    "session_id",
                    "<empty>",
                    "non-empty session identifier",
                    "pass the active Fabushi session ID (e.g. `sess_01`)",
                ),
            });
        }
        if tool_clean.is_empty() {
            return Err(EngineError::InvalidMetaToolArgs {
                name: "<empty>".into(),
                reason: format_actionable_error(
                    "dispatch_tool_call rejected",
                    "tool_name",
                    "<empty>",
                    "registered tool name or meta-tool (`tool_search`, `tool_describe`, `tool_call`)",
                    "call `tool_search` with {\"query\": \"<keywords>\"} to discover tools",
                ),
            });
        }

        let sanitized = sanitize_tool_arguments(raw_args);
        let clean = sanitized.value;
        let stripped = sanitized.stripped_fields;
        if !stripped.is_empty() {
            tracing::warn!(
                session_id = %session_clean,
                tool = %tool_clean,
                stripped_fields = ?stripped,
                phase = "tool_sanitize",
                error_code = "untrusted_trust_fields_stripped",
                "Stripped privileged trust-boundary fields from LLM tool arguments"
            );
        }

        match tool_clean {
            META_TOOL_SEARCH => {
                if !clean.is_object() {
                    return Err(EngineError::InvalidMetaToolArgs {
                        name: META_TOOL_SEARCH.into(),
                        reason: format_actionable_error(
                            "tool_search expects JSON object arguments",
                            "arguments",
                            json_type_name(&clean),
                            "JSON object {\"query\": \"<non-empty string>\", \"limit\": 1..=20}",
                            "pass {\"query\": \"database migration\", \"limit\": 8}",
                        ),
                    });
                }
                let query = match clean.get("query") {
                    Some(Value::String(s)) if !s.trim().is_empty() => s.trim(),
                    Some(other) => {
                        return Err(EngineError::InvalidMetaToolArgs {
                            name: META_TOOL_SEARCH.into(),
                            reason: format_actionable_error(
                                "tool_search missing non-empty query",
                                "query",
                                json_type_name(other),
                                "non-empty string",
                                "pass {\"query\": \"<search keywords>\", \"limit\": 8}",
                            ),
                        });
                    }
                    None => {
                        return Err(EngineError::InvalidMetaToolArgs {
                            name: META_TOOL_SEARCH.into(),
                            reason: format_actionable_error(
                                "tool_search missing required field",
                                "query",
                                "<missing>",
                                "non-empty string",
                                "pass {\"query\": \"<search keywords>\", \"limit\": 8}",
                            ),
                        });
                    }
                };
                let limit = match clean.get("limit") {
                    None | Some(Value::Null) => 8usize,
                    Some(v) => match v.as_u64() {
                        Some(n) if n >= 1 => (n as usize).clamp(1, 20),
                        _ => {
                            return Err(EngineError::InvalidMetaToolArgs {
                                name: META_TOOL_SEARCH.into(),
                                reason: format_actionable_error(
                                    "tool_search invalid limit",
                                    "limit",
                                    &bounded_diag_snippet(&v.to_string(), 32),
                                    "positive integer in 1..=20",
                                    "omit `limit` (defaults to 8) or pass an integer like 5",
                                ),
                            });
                        }
                    },
                };
                let hits = self.catalog.lock().search(query, limit);
                tracing::debug!(
                    session_id = %session_clean,
                    tool = META_TOOL_SEARCH,
                    phase = "tool_dispatch_complete",
                    hits_count = hits.len(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Completed progressive tool_search"
                );
                return Ok(ToolDispatchOutcome {
                    tool_name: META_TOOL_SEARCH.into(),
                    result: json!({ "hits": hits }),
                    stripped_trust_fields: stripped,
                    hydrated_tool: None,
                });
            }
            META_TOOL_DESCRIBE => {
                if !clean.is_object() {
                    return Err(EngineError::InvalidMetaToolArgs {
                        name: META_TOOL_DESCRIBE.into(),
                        reason: format_actionable_error(
                            "tool_describe expects JSON object arguments",
                            "arguments",
                            json_type_name(&clean),
                            "JSON object {\"name\": \"<registered tool name>\"}",
                            "pass {\"name\": \"<tool name from tool_search>\"}",
                        ),
                    });
                }
                let target_name = match clean.get("name") {
                    Some(Value::String(s)) if !s.trim().is_empty() => s.trim(),
                    other => {
                        let received = other.map(json_type_name).unwrap_or("<missing>");
                        return Err(EngineError::InvalidMetaToolArgs {
                            name: META_TOOL_DESCRIBE.into(),
                            reason: format_actionable_error(
                                "tool_describe missing target tool name",
                                "name",
                                received,
                                "non-empty string",
                                "pass {\"name\": \"<tool name from tool_search>\"}",
                            ),
                        });
                    }
                };
                let detail = self.catalog.lock().describe(target_name).ok_or_else(|| {
                    EngineError::UnknownTool {
                        name: target_name.to_string(),
                    }
                })?;
                let result_val = serde_json::to_value(&detail).map_err(|err| {
                    tracing::error!(
                        session_id = %session_clean,
                        tool = %target_name,
                        phase = "tool_describe_serialize",
                        error_code = "tool_schema_serialize_failed",
                        error = %err,
                        "Failed to serialize tool schema detail"
                    );
                    EngineError::ToolExecutionFailed {
                        name: META_TOOL_DESCRIBE.into(),
                        reason: format!("failed to serialize tool schema for `{target_name}`: {err}"),
                    }
                })?;
                self.with_session(session_clean, |ctx| {
                    ctx.hydrated_tools.insert(detail.name.clone());
                });
                tracing::debug!(
                    session_id = %session_clean,
                    tool = META_TOOL_DESCRIBE,
                    hydrated_tool = %detail.name,
                    phase = "tool_dispatch_complete",
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Hydrated tool schema into session"
                );
                return Ok(ToolDispatchOutcome {
                    tool_name: META_TOOL_DESCRIBE.into(),
                    result: result_val,
                    stripped_trust_fields: stripped,
                    hydrated_tool: Some(detail.name),
                });
            }
            META_TOOL_CALL => {
                if !clean.is_object() {
                    return Err(EngineError::InvalidMetaToolArgs {
                        name: META_TOOL_CALL.into(),
                        reason: format_actionable_error(
                            "tool_call expects JSON object arguments",
                            "arguments",
                            json_type_name(&clean),
                            "JSON object {\"name\": \"<tool>\", \"arguments\": { ... }}",
                            "pass {\"name\": \"<tool>\", \"arguments\": {\"key\": \"value\"}}",
                        ),
                    });
                }
                let target_name = match clean.get("name") {
                    Some(Value::String(s)) if !s.trim().is_empty() => s.trim(),
                    other => {
                        let received = other.map(json_type_name).unwrap_or("<missing>");
                        return Err(EngineError::InvalidMetaToolArgs {
                            name: META_TOOL_CALL.into(),
                            reason: format_actionable_error(
                                "tool_call missing target tool name",
                                "name",
                                received,
                                "non-empty string",
                                "pass {\"name\": \"<tool>\", \"arguments\": { ... }}",
                            ),
                        });
                    }
                };
                let inner_args = match clean.get("arguments") {
                    None | Some(Value::Null) => json!({}),
                    Some(v) if v.is_object() => v.clone(),
                    Some(other) => {
                        return Err(EngineError::InvalidMetaToolArgs {
                            name: META_TOOL_CALL.into(),
                            reason: format_actionable_error(
                                "tool_call `arguments` must be a JSON object",
                                "arguments",
                                json_type_name(other),
                                "JSON object matching the tool's parameter schema",
                                "call `tool_describe` for the tool schema and pass a JSON object under `arguments`",
                            ),
                        });
                    }
                };
                return self
                    .execute_concrete_tool(
                        session_clean,
                        target_name,
                        inner_args,
                        stripped,
                        require_approval_for_tool,
                        executor,
                        started,
                    )
                    .await;
            }
            other => {
                return self
                    .execute_concrete_tool(
                        session_clean,
                        other,
                        clean,
                        stripped,
                        require_approval_for_tool,
                        executor,
                        started,
                    )
                    .await;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_concrete_tool(
        &self,
        session_id: &str,
        target_name: &str,
        clean_args: Value,
        stripped: Vec<String>,
        require_approval: bool,
        executor: &dyn ToolExecutor,
        started: Instant,
    ) -> Result<ToolDispatchOutcome, EngineError> {
        let exists = self
            .catalog
            .lock()
            .resolve_call_target(target_name)
            .is_some();
        if !exists {
            tracing::warn!(
                session_id = %session_id,
                tool = %target_name,
                phase = "tool_resolve",
                elapsed_ms = started.elapsed().as_millis() as u64,
                error_code = "engine_unknown_tool",
                "Rejected invocation of unregistered tool"
            );
            return Err(EngineError::UnknownTool {
                name: target_name.to_string(),
            });
        }

        if require_approval {
            let cmd_opt = clean_args.get("command").and_then(Value::as_str);
            if let ApprovalCheckResult::RequiresApproval {
                reason,
                args_sha256,
            } = self
                .approvals
                .check_and_consume(session_id, target_name, &clean_args, cmd_opt)
            {
                tracing::info!(
                    session_id = %session_id,
                    tool = %target_name,
                    args_sha256 = %args_sha256,
                    phase = "tool_approval_gate",
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    error_code = "engine_approval_required",
                    "Tool execution paused pending value-bound user approval"
                );
                return Err(EngineError::ApprovalRequired {
                    name: target_name.to_string(),
                    args_sha256,
                    reason,
                });
            }
        }

        let result = executor
            .execute(session_id, target_name, clean_args)
            .await
            .map_err(|reason| {
                let safe_reason = bounded_diag_snippet(&reason, 512);
                tracing::error!(
                    session_id = %session_id,
                    tool = %target_name,
                    phase = "tool_execute",
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    error_code = "engine_tool_execution_failed",
                    error = %safe_reason,
                    "Concrete tool execution failed"
                );
                EngineError::ToolExecutionFailed {
                    name: target_name.to_string(),
                    reason: safe_reason,
                }
            })?;

        tracing::info!(
            session_id = %session_id,
            tool = %target_name,
            phase = "tool_execute_complete",
            elapsed_ms = started.elapsed().as_millis() as u64,
            "Concrete tool execution completed"
        );
        Ok(ToolDispatchOutcome {
            tool_name: target_name.to_string(),
            result,
            stripped_trust_fields: stripped,
            hydrated_tool: None,
        })
    }
}

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
