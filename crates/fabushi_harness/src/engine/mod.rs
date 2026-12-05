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

pub use dag::{
    AgentMailbox, DagError, DagExecutionPlan, DagTaskNode, DagTaskSpec, DagTaskStatus,
    MailboxMessage, MailboxMessageKind,
};
pub use runner::{
    DagRunReport, DagWorkerContext, DagWorkerExecutor, EngineError, FabushiAgentEngine,
    SessionTurnContext, ToolDispatchOutcome, ToolExecutor,
};
