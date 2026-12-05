//! Multi-agent DAG execution orchestration (`FabushiAgentEngine::run_dag`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};
use tokio::task::JoinSet;

use crate::engine::dag::{
    DagError, DagExecutionPlan, DagTaskSpec, DagTaskStatus, MailboxMessageKind,
};
use crate::engine::p0::{bounded_diag_snippet, format_actionable_error};
use crate::engine::runner::{
    DagRunReport, DagWorkerContext, DagWorkerExecutor, EngineError, FabushiAgentEngine,
};
use crate::security::capability::{CapabilityToken, SubagentCapabilityRequest};
use crate::workspace::{WorkspaceError, WorkspaceLease, WorkspaceManager};

impl FabushiAgentEngine {
    /// Executes a validated multi-agent DAG plan with real concurrency, monotonic capability
    /// attenuation, `consumer_generation` fencing, typed [`crate::engine::dag::AgentMailbox`] updates, and
    /// isolated [`WorkspaceLease`] acquisition:
    /// - `requires_write == false` -> [`WorkspaceManager::acquire_read_only_inherit`]
    /// - `requires_write == true` -> [`WorkspaceManager::acquire_git_worktree`] (or
    ///   [`WorkspaceManager::acquire_temp_sandbox`] when `workspace_root` is not a git repo)
    pub async fn run_dag(
        &self,
        run_id: impl Into<String>,
        specs: Vec<DagTaskSpec>,
        parent_capability: &CapabilityToken,
        workspace_root: &Path,
        worker_executor: Arc<dyn DagWorkerExecutor>,
    ) -> Result<DagRunReport, EngineError> {
        let run_started = Instant::now();
        let run_id = run_id.into();
        if !workspace_root.is_dir() {
            return Err(EngineError::InvalidMetaToolArgs {
                name: "run_dag".into(),
                reason: format_actionable_error(
                    "DAG workspace_root is not an existing directory",
                    "workspace_root",
                    &workspace_root.display().to_string(),
                    "existing readable directory path",
                    "create the workspace directory or pass the repository root path",
                ),
            });
        }
        let mut plan = DagExecutionPlan::build(&run_id, specs)?;
        let run_id = plan.run_id().to_string();
        let generation = plan.consumer_generation();
        self.mailbox.set_run_generation(&run_id, generation);
        tracing::info!(
            run_id = %run_id,
            generation,
            node_count = plan.nodes().len(),
            phase = "dag_start",
            "Starting Fabushi multi-agent DAG execution"
        );

        let mut in_flight: JoinSet<(String, u64, Instant, Result<Value, String>)> = JoinSet::new();
        let mut runtime_error: Option<String> = None;

        loop {
            if parent_capability.is_cancelled() {
                tracing::warn!(
                    run_id = %run_id,
                    phase = "dag_cancelled",
                    elapsed_ms = run_started.elapsed().as_millis() as u64,
                    error_code = "dag_cancelled",
                    "Parent capability cancelled; aborting in-flight DAG workers"
                );
                in_flight.abort_all();
                plan.cancel_remaining();
                break;
            }

            // Spawn all currently ready DAG nodes concurrently.
            let ready = plan.ready_task_ids();
            for task_id in ready {
                let task_gen = plan.mark_running(&task_id)?;
                let node =
                    plan.get_node(&task_id)
                        .cloned()
                        .ok_or_else(|| DagError::TaskNotFound {
                            task_id: task_id.clone(),
                        })?;

                let child_cap =
                    parent_capability.derive_child(&SubagentCapabilityRequest::default())?;

                let ws_root_owned = workspace_root.to_path_buf();
                let wt_root_owned = self.worktrees_root.clone();
                let slug = format!("{run_id}-{task_id}");
                let requires_write = node.requires_write;
                let preferred_branch = node.preferred_branch.clone();
                let lease_join = tokio::task::spawn_blocking(
                    move || -> Result<WorkspaceLease, WorkspaceError> {
                        if requires_write {
                            match WorkspaceManager::acquire_git_worktree(
                                &ws_root_owned,
                                &wt_root_owned,
                                &slug,
                                preferred_branch.as_deref(),
                                true,
                            ) {
                                Ok(wt_lease) => Ok(wt_lease),
                                Err(WorkspaceError::NotAGitRepository { .. }) => {
                                    WorkspaceManager::acquire_temp_sandbox(&slug)
                                }
                                Err(err) => Err(err),
                            }
                        } else {
                            WorkspaceManager::acquire_read_only_inherit(&ws_root_owned)
                        }
                    },
                )
                .await;
                let lease = match lease_join {
                    Ok(Ok(l)) => l,
                    Ok(Err(ws_err)) => {
                        tracing::error!(
                            run_id = %run_id,
                            task_id = %task_id,
                            phase = "dag_workspace_lease",
                            elapsed_ms = run_started.elapsed().as_millis() as u64,
                            error_code = "dag_workspace_lease_failed",
                            error = %bounded_diag_snippet(&ws_err.to_string(), 300),
                            "Failed acquiring isolated workspace lease; aborting DAG run"
                        );
                        in_flight.abort_all();
                        plan.cancel_remaining();
                        self.mailbox.clear_run(&run_id);
                        return Err(EngineError::Workspace(ws_err));
                    }
                    Err(join_err) => {
                        tracing::error!(
                            run_id = %run_id,
                            task_id = %task_id,
                            phase = "dag_workspace_lease",
                            elapsed_ms = run_started.elapsed().as_millis() as u64,
                            error_code = "dag_workspace_join_failed",
                            error = %join_err,
                            "Blocking workspace lease task panicked; aborting DAG run"
                        );
                        in_flight.abort_all();
                        plan.cancel_remaining();
                        self.mailbox.clear_run(&run_id);
                        return Err(EngineError::ToolExecutionFailed {
                            name: "workspace_lease".into(),
                            reason: format!("blocking workspace task failed: {join_err}"),
                        });
                    }
                };

                let mut dep_outputs = BTreeMap::new();
                for dep in &node.dependencies {
                    if let Some(out) = plan.get_node(dep).and_then(|d| d.output.clone()) {
                        dep_outputs.insert(dep.clone(), out);
                    }
                }

                if let Err(err) = self.mailbox.send(
                    &run_id,
                    "coordinator",
                    &task_id,
                    task_gen,
                    MailboxMessageKind::TaskAssigned,
                    json!({ "workspace": lease.working_dir().to_string_lossy() }),
                ) {
                    tracing::warn!(
                        run_id = %run_id,
                        task_id = %task_id,
                        phase = "dag_mailbox_assign",
                        error_code = "dag_mailbox_send_failed",
                        error = %err,
                        "Failed delivering TaskAssigned mailbox message"
                    );
                }

                let ctx = DagWorkerContext {
                    run_id: run_id.clone(),
                    task: node,
                    consumer_generation: task_gen,
                    capability: child_cap,
                    workspace_lease: lease,
                    dependency_outputs: dep_outputs,
                };
                let exec_c = Arc::clone(&worker_executor);
                let task_started = Instant::now();
                in_flight.spawn(async move {
                    let res = exec_c.execute_node(&ctx).await;
                    (task_id, task_gen, task_started, res)
                });
            }

            if in_flight.is_empty() {
                if plan.has_failures() {
                    plan.cancel_remaining();
                }
                break;
            }

            let joined = tokio::select! {
                _ = parent_capability.cancel_token().cancelled() => {
                    tracing::warn!(
                        run_id = %run_id,
                        phase = "dag_cancelled",
                        elapsed_ms = run_started.elapsed().as_millis() as u64,
                        error_code = "dag_cancelled",
                        "Parent capability cancelled mid-flight; aborting DAG workers"
                    );
                    in_flight.abort_all();
                    plan.cancel_remaining();
                    break;
                }
                next = in_flight.join_next() => next,
            };

            let Some(join_res) = joined else {
                break;
            };
            match join_res {
                Ok((task_id, task_gen, task_started, Ok(output))) => {
                    plan.complete_task(&task_id, task_gen, output.clone())?;
                    tracing::info!(
                        run_id = %run_id,
                        task_id = %task_id,
                        generation = task_gen,
                        phase = "dag_node_completed",
                        elapsed_ms = task_started.elapsed().as_millis() as u64,
                        "DAG worker task completed"
                    );
                    if let Err(err) = self.mailbox.send(
                        &run_id,
                        &task_id,
                        "coordinator",
                        task_gen,
                        MailboxMessageKind::Completed,
                        output,
                    ) {
                        tracing::warn!(
                            run_id = %run_id,
                            task_id = %task_id,
                            phase = "dag_mailbox_complete",
                            error_code = "dag_mailbox_send_failed",
                            error = %err,
                            "Failed delivering Completed mailbox message"
                        );
                    }
                }
                Ok((task_id, task_gen, task_started, Err(err_msg))) => {
                    let safe_err = bounded_diag_snippet(&err_msg, 512);
                    plan.fail_task(&task_id, task_gen, safe_err.clone())?;
                    tracing::error!(
                        run_id = %run_id,
                        task_id = %task_id,
                        generation = task_gen,
                        phase = "dag_node_failed",
                        elapsed_ms = task_started.elapsed().as_millis() as u64,
                        error_code = "dag_node_execution_failed",
                        error = %safe_err,
                        "DAG worker task failed"
                    );
                    if let Err(err) = self.mailbox.send(
                        &run_id,
                        &task_id,
                        "coordinator",
                        task_gen,
                        MailboxMessageKind::Failed,
                        json!({ "error": safe_err }),
                    ) {
                        tracing::warn!(
                            run_id = %run_id,
                            task_id = %task_id,
                            phase = "dag_mailbox_failed",
                            error_code = "dag_mailbox_send_failed",
                            error = %err,
                            "Failed delivering Failed mailbox message"
                        );
                    }
                }
                Err(join_err) => {
                    let safe_err = bounded_diag_snippet(&join_err.to_string(), 300);
                    tracing::error!(
                        run_id = %run_id,
                        phase = "dag_worker_join",
                        elapsed_ms = run_started.elapsed().as_millis() as u64,
                        error_code = "dag_worker_panic",
                        error = %safe_err,
                        "DAG worker task panicked or aborted unexpectedly; aborting remaining tasks"
                    );
                    runtime_error = Some(safe_err.clone());
                    in_flight.abort_all();
                    plan.cancel_remaining();
                    if let Err(err) = self.mailbox.send(
                        &run_id,
                        "runtime",
                        "coordinator",
                        generation,
                        MailboxMessageKind::Failed,
                        json!({ "error": safe_err }),
                    ) {
                        tracing::warn!(
                            run_id = %run_id,
                            phase = "dag_mailbox_panic",
                            error_code = "dag_mailbox_send_failed",
                            error = %err,
                            "Failed delivering runtime panic mailbox message"
                        );
                    }
                    break;
                }
            }
        }

        let mut node_statuses = BTreeMap::new();
        let mut node_outputs = BTreeMap::new();
        let mut node_errors = BTreeMap::new();
        for (id, node) in plan.nodes() {
            node_statuses.insert(id.clone(), node.status);
            if let Some(out) = &node.output {
                node_outputs.insert(id.clone(), out.clone());
            }
            if let Some(err) = &node.error {
                node_errors.insert(id.clone(), err.clone());
            }
        }
        if let Some(err) = runtime_error {
            node_errors.insert("_runtime".to_string(), err);
        }

        let mailbox_messages = self.mailbox.drain_inbox(&run_id, "coordinator");
        self.mailbox.clear_run(&run_id);
        tracing::info!(
            run_id = %run_id,
            phase = "dag_finish",
            elapsed_ms = run_started.elapsed().as_millis() as u64,
            completed_nodes = node_statuses.values().filter(|&&s| s == DagTaskStatus::Completed).count(),
            failed_nodes = node_errors.len(),
            "Completed Fabushi multi-agent DAG run"
        );
        Ok(DagRunReport {
            run_id,
            consumer_generation: plan.consumer_generation(),
            node_statuses,
            node_outputs,
            node_errors,
            mailbox_messages,
        })
    }
}
