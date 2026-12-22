//! Evidence-grounded durable Task Orchestrator (`FabushiTaskOrchestrator`).
//!
//! Coordinates durable 8-state task lifecycles persisted in [`crate::storage::FabushiStateDb`]
//! (`kv_state`, preserving `CURRENT_SCHEMA_VERSION = 12`), profile conflict scheduling,
//! monotonic budget tightening, crash/target-drift recovery, and role-scoped whiteboards.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use parking_lot::Mutex;
use serde_json::json;
use uuid::Uuid;

use super::task_assessor::{
    evaluate_assessment_on_task, push_task_event, transition_task, validate_and_resolve_plan,
};
pub use super::task_types::*;
use super::task_whiteboard::{
    RenderedWhiteboardEntry, StepDetailsPage, StepObservation, WhiteboardRole,
    WhiteboardStepRecord, is_non_evidence_tool, read_step_details,
    render_whiteboard_for_role_with_deps,
};
use crate::storage::FabushiStateDb;

/// Single-kernel durable Task Orchestrator backed by [`FabushiStateDb`].
pub struct FabushiTaskOrchestrator {
    state_db: Arc<FabushiStateDb>,
    lock: Mutex<()>,
}

impl FabushiTaskOrchestrator {
    pub fn new(state_db: Arc<FabushiStateDb>) -> Self {
        Self {
            state_db,
            lock: Mutex::new(()),
        }
    }

    fn kv_key(task_id: &str) -> String {
        format!("{TASK_ORCH_KV_PREFIX}{task_id}")
    }

    fn load(&self, task_id: &str) -> Result<DurableTaskRecord, TaskOrchestratorError> {
        let raw = self
            .state_db
            .kv_get(&Self::kv_key(task_id))?
            .ok_or_else(|| TaskOrchestratorError::NotFound {
                task_id: task_id.to_string(),
            })?;
        serde_json::from_str(&raw).map_err(|e| TaskOrchestratorError::Storage(e.to_string()))
    }

    fn save(&self, task: &mut DurableTaskRecord) -> Result<(), TaskOrchestratorError> {
        task.revision = task.revision.saturating_add(1);
        task.updated_at_ms = Utc::now().timestamp_millis();
        let json_str = serde_json::to_string(task)
            .map_err(|e| TaskOrchestratorError::Storage(e.to_string()))?;
        self.state_db.kv_set(&Self::kv_key(&task.task_id), &json_str)?;
        Ok(())
    }

    /// Creates and persists a new task in `Planning` state.
    pub fn start_task(&self, req: StartTaskRequest) -> Result<DurableTaskRecord, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        let task_id = req
            .task_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("task_{}", Uuid::new_v4().simple()));
        if self.state_db.kv_get(&Self::kv_key(&task_id))?.is_some() {
            return Err(TaskOrchestratorError::AlreadyExists { task_id });
        }
        let query = req.query.trim().to_string();
        if query.is_empty() {
            return Err(TaskOrchestratorError::InvalidPlan {
                code: "empty_query".to_string(),
                message: "task query must be non-empty".to_string(),
            });
        }
        let now = Utc::now().timestamp_millis();
        let mut task = DurableTaskRecord {
            task_id,
            query: query.clone(),
            mode: req.mode,
            status: TaskLifecycleState::Planning,
            revision: 0,
            plan_generation: Uuid::new_v4().simple().to_string(),
            config_fingerprint: req.config_fingerprint,
            limits: req.limits,
            used_requests: 0,
            attempted_steps: 0,
            approve_tools: req.approve_tools,
            require_reapproval: !req.approve_tools,
            unattended: req.unattended,
            unattended_recoveries: 0,
            evidence_recovery_used: false,
            assessment_corrections: 0,
            requirements: vec![query],
            active_plan: Vec::new(),
            step_definitions: BTreeMap::new(),
            step_results: BTreeMap::new(),
            in_flight_steps: Vec::new(),
            reviewed_interruptions: BTreeSet::new(),
            target_fingerprint: TargetStateFingerprint::default(),
            requests: Vec::new(),
            assessment_feedback: None,
            final_assessment: None,
            events: Vec::new(),
            created_at_ms: now,
            updated_at_ms: now,
        };
        let mode = task.mode;
        push_task_event(&mut task, "task_started", json!({ "mode": mode }));
        self.save(&mut task)?;
        Ok(task)
    }

    pub fn get_task(&self, task_id: &str) -> Result<DurableTaskRecord, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        self.load(task_id)
    }

    pub fn list_tasks(&self) -> Result<Vec<DurableTaskRecord>, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        let rows = self.state_db.kv_list_prefix(TASK_ORCH_KV_PREFIX)?;
        let mut out = Vec::with_capacity(rows.len());
        for (_, raw) in rows {
            if let Ok(rec) = serde_json::from_str::<DurableTaskRecord>(&raw) {
                out.push(rec);
            }
        }
        out.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
        Ok(out)
    }

    /// Pre-dispatch atomic model request reservation (reserving 1 slot for assessment when
    /// `reserve_for_assessment` is true). Returns `true` when remaining budget <= 15%.
    pub fn reserve_model_request(
        &self,
        task_id: &str,
        reserve_for_assessment: bool,
    ) -> Result<bool, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        let mut task = self.load(task_id)?;
        if task.status.is_terminal() {
            return Err(TaskOrchestratorError::TerminalTask {
                task_id: task.task_id,
                state: task.status,
            });
        }
        if let Some(cap) = task.limits.max_model_requests {
            let effective_cap = if reserve_for_assessment {
                cap.saturating_sub(1)
            } else {
                cap
            };
            if task.used_requests >= effective_cap {
                return Err(TaskOrchestratorError::BudgetExceeded {
                    dimension: "max_model_requests".to_string(),
                    message: format!("used {} of cap {}", task.used_requests, effective_cap),
                });
            }
        }
        task.used_requests = task.used_requests.saturating_add(1);
        let used_requests = task.used_requests;
        push_task_event(
            &mut task,
            "model_request_started",
            json!({ "used_requests": used_requests }),
        );
        self.save(&mut task)?;
        let low_budget = task.limits.max_model_requests.is_some_and(|cap| {
            let rem = cap.saturating_sub(task.used_requests) as f64;
            rem <= (cap as f64) * LOW_BUDGET_FRACTION
        });
        Ok(low_budget)
    }

    /// Validates and atomically activates a planner-proposed DAG plan (with completed-step reuse).
    pub fn activate_plan(
        &self,
        task_id: &str,
        proposal: TaskPlanProposal,
    ) -> Result<DurableTaskRecord, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        let mut task = self.load(task_id)?;
        if task.status.is_terminal() {
            return Err(TaskOrchestratorError::TerminalTask {
                task_id: task.task_id,
                state: task.status,
            });
        }
        if let Some(req) = task.requests.iter().find(|r| r.status == "pending") {
            return Err(TaskOrchestratorError::PendingRequest {
                request_id: req.request_id.clone(),
            });
        }
        if proposal.steps.is_empty() {
            return Err(TaskOrchestratorError::InvalidPlan {
                code: "empty_plan".to_string(),
                message: "plan must contain at least one step".to_string(),
            });
        }
        if proposal.steps.len() > task.limits.max_steps as usize {
            return Err(TaskOrchestratorError::InvalidPlan {
                code: "plan_step_limit_exceeded".to_string(),
                message: format!(
                    "plan has {} steps exceeding limit {}",
                    proposal.steps.len(),
                    task.limits.max_steps
                ),
            });
        }

        let resolved = validate_and_resolve_plan(&task, &proposal.steps)?;
        for req_line in &proposal.requirements {
            let trimmed = req_line.trim();
            if !trimmed.is_empty() && !task.requirements.iter().any(|r| r == trimmed) {
                task.requirements.push(trimmed.to_string());
            }
        }
        for step in &resolved {
            task.step_definitions.insert(step.id.clone(), step.clone());
        }
        task.active_plan = resolved;
        task.plan_generation = Uuid::new_v4().simple().to_string();
        task.assessment_corrections = 0;
        task.assessment_feedback = None;
        for req in &mut task.requests {
            if req.status == "pending" && req.kind == "approval" {
                req.status = "superseded".to_string();
            }
        }
        transition_task(&mut task, TaskLifecycleState::Running)?;
        let payload = json!({
            "plan_generation": task.plan_generation,
            "step_count": task.active_plan.len(),
            "requirements_count": task.requirements.len(),
        });
        push_task_event(&mut task, "plan_activated", payload);
        self.save(&mut task)?;
        Ok(task)
    }


    /// Selects the next conflict-free batch of ready steps respecting execution mode,
    /// resource locks (`BrowserUse` ∥ `TerminalUse`, `ComputerUse` exclusive), and step budget.
    pub fn schedule_next_batch(
        &self,
        task_id: &str,
    ) -> Result<Vec<TaskPlanStep>, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        let mut task = self.load(task_id)?;
        if task.status != TaskLifecycleState::Running {
            return Ok(Vec::new());
        }
        let completed: HashSet<&str> = task
            .step_results
            .values()
            .filter(|r| r.status == "completed")
            .map(|r| r.step_id.as_str())
            .collect();
        let max_batch = match task.mode {
            TaskExecutionMode::Sequential => 1,
            TaskExecutionMode::Parallel => task.limits.concurrency.max(1),
        };
        let mut remaining_step_budget = task.limits.max_steps.saturating_sub(task.attempted_steps);
        let mut held: HashSet<ExecutionResourceLock> = HashSet::new();
        let mut batch = Vec::new();

        for step in &task.active_plan {
            if batch.len() >= max_batch || remaining_step_budget == 0 {
                break;
            }
            if task.step_results.contains_key(&step.id) || task.in_flight_steps.contains(&step.id) {
                continue;
            }
            if !step.dependencies.iter().all(|d| completed.contains(d.as_str())) {
                continue;
            }
            let Some(profile) = step.profile else {
                continue;
            };
            let locks = profile.resource_locks();
            if locks.iter().any(|l| held.contains(l)) {
                continue;
            }
            for l in locks {
                held.insert(*l);
            }
            batch.push(step.clone());
            remaining_step_budget = remaining_step_budget.saturating_sub(1);
        }

        if !batch.is_empty() {
            for s in &batch {
                task.in_flight_steps.push(s.id.clone());
                task.attempted_steps = task.attempted_steps.saturating_add(1);
            }
            task.target_fingerprint = TargetStateFingerprint::default();
            push_task_event(
                &mut task,
                "steps_started",
                json!({ "steps": batch.iter().map(|s| &s.id).collect::<Vec<_>>() }),
            );
            self.save(&mut task)?;
        }
        Ok(batch)
    }

    /// Commits a settled step result, enforcing non-evidence tool rejection on cited proof.
    pub fn record_step_result(
        &self,
        task_id: &str,
        result: TaskStepRecord,
    ) -> Result<DurableTaskRecord, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        let mut task = self.load(task_id)?;
        if task.status.is_terminal() {
            return Err(TaskOrchestratorError::TerminalTask {
                task_id: task.task_id,
                state: task.status,
            });
        }
        if let Some(out) = &result.output {
            let obs_map: HashMap<&str, &StepObservation> = result
                .observations
                .iter()
                .map(|o| (o.observation_id.as_str(), o))
                .collect();
            for eid in &out.evidence {
                let Some(obs) = obs_map.get(eid.as_str()) else {
                    return Err(TaskOrchestratorError::InvalidPlan {
                        code: "unknown_step_evidence".to_string(),
                        message: format!(
                            "step `{}` cited unknown observation `{eid}`",
                            result.step_id
                        ),
                    });
                };
                if is_non_evidence_tool(&obs.tool) {
                    return Err(TaskOrchestratorError::InvalidPlan {
                        code: "non_evidence_tool_cited".to_string(),
                        message: format!(
                            "tool `{}` cannot be cited as evidence in step `{}`",
                            obs.tool, result.step_id
                        ),
                    });
                }
            }
        }
        task.in_flight_steps.retain(|id| id != &result.step_id);
        let step_id = result.step_id.clone();
        let status = result.status.clone();
        task.step_results.insert(step_id.clone(), result);
        push_task_event(
            &mut task,
            "step_settled",
            json!({ "step_id": step_id, "status": status }),
        );
        self.save(&mut task)?;
        Ok(task)
    }


    /// Evaluates a tool-free Assessor proposal against strict evidence-grounded completion rules.
    pub fn submit_assessment(
        &self,
        task_id: &str,
        proposal: TaskAssessmentProposal,
        rest_target: Option<TargetStateFingerprint>,
    ) -> Result<AssessmentVerdict, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        let mut task = self.load(task_id)?;
        let verdict = evaluate_assessment_on_task(&mut task, proposal, rest_target)?;
        self.save(&mut task)?;
        Ok(verdict)
    }

    /// Pauses an active task at rest and records its target fingerprint.
    pub fn pause_task(
        &self,
        task_id: &str,
        target_fingerprint: TargetStateFingerprint,
    ) -> Result<DurableTaskRecord, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        let mut task = self.load(task_id)?;
        if task.status == TaskLifecycleState::Interrupted {
            return Err(TaskOrchestratorError::RecoveryRequired {
                reason: "interrupted task must be resumed/recovered rather than paused".to_string(),
            });
        }
        transition_task(&mut task, TaskLifecycleState::Paused)?;
        task.target_fingerprint = target_fingerprint;
        push_task_event(&mut task, "task_paused", json!({}));
        self.save(&mut task)?;
        Ok(task)
    }

    /// Permanently stops a non-terminal task, superseding all pending pause/replan/input requests.
    pub fn stop_task(&self, task_id: &str) -> Result<DurableTaskRecord, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        let mut task = self.load(task_id)?;
        for req in &mut task.requests {
            if req.status == "pending" {
                req.status = "superseded".to_string();
            }
        }
        transition_task(&mut task, TaskLifecycleState::Stopped)?;
        push_task_event(&mut task, "task_stopped", json!({}));
        self.save(&mut task)?;
        Ok(task)
    }

    /// Records runner crash/loss on active tasks, marking them `Interrupted` without losing progress.
    pub fn mark_runner_interrupted(
        &self,
        task_id: &str,
        reason: &str,
    ) -> Result<DurableTaskRecord, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        let mut task = self.load(task_id)?;
        if task.status.is_active() {
            transition_task(&mut task, TaskLifecycleState::Interrupted)?;
            push_task_event(&mut task, "interrupted", json!({ "reason": reason }));
            self.save(&mut task)?;
        }
        Ok(task)
    }

    /// Answers a pending human/recovery/approval request (rejecting stale or conflicting answers).
    pub fn respond_request(
        &self,
        task_id: &str,
        request_id: &str,
        response: &str,
    ) -> Result<DurableTaskRecord, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        let mut task = self.load(task_id)?;
        if task.status.is_terminal() {
            return Err(TaskOrchestratorError::TerminalTask {
                task_id: task.task_id,
                state: task.status,
            });
        }
        let Some(req) = task.requests.iter_mut().find(|r| r.request_id == request_id) else {
            return Err(TaskOrchestratorError::InvalidRequest {
                request_id: request_id.to_string(),
            });
        };
        if req.status != "pending" {
            return Err(TaskOrchestratorError::InvalidRequest {
                request_id: request_id.to_string(),
            });
        }
        req.status = "answered".to_string();
        req.response = Some(response.to_string());
        let question = req.question.clone();
        let kind = req.kind.clone();
        if kind != "recovery" {
            task.requirements
                .push(format!("User response to {question}: {response}"));
        }
        push_task_event(
            &mut task,
            "request_answered",
            json!({ "request_id": request_id, "kind": kind }),
        );
        self.save(&mut task)?;
        Ok(task)
    }

    /// Resumes a `Paused`, `AwaitingInput`, or `Interrupted` task while enforcing:
    /// 1. Exact configuration fingerprint immutability.
    /// 2. Monotonic limit tightening (`min(saved, incoming)`).
    /// 3. Crash / uncertain-call / target-drift recovery (revoking `approve_tools`!).
    pub fn resume_task(
        &self,
        task_id: &str,
        config_fingerprint: &str,
        incoming_limits: TaskBudgetLimits,
        fresh_target: TargetStateFingerprint,
    ) -> Result<DurableTaskRecord, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        let mut task = self.load(task_id)?;
        if task.status.is_terminal() {
            return Err(TaskOrchestratorError::TerminalTask {
                task_id: task.task_id,
                state: task.status,
            });
        }
        if task.config_fingerprint != config_fingerprint {
            return Err(TaskOrchestratorError::ConfigurationChanged);
        }
        task.limits = task.limits.tighten_with(&incoming_limits);

        // Identify affected steps from crash or uncertain execution.
        let mut affected: BTreeSet<String> = task.in_flight_steps.iter().cloned().collect();
        for rec in task.step_results.values() {
            if (rec.uncertain_call_id.is_some()
                || !rec.pending_operation_ids.is_empty()
                || (task.status == TaskLifecycleState::Interrupted && rec.status == "interrupted"))
                && !task.reviewed_interruptions.contains(&rec.step_id)
            {
                affected.insert(rec.step_id.clone());
            }
        }

        let target_drifted =
            !task.target_fingerprint.is_empty() && task.target_fingerprint != fresh_target;

        // Check if an existing recovery request has been answered cleanly.
        if let Some(ans_req) = task
            .requests
            .iter_mut()
            .find(|r| r.kind == "recovery" && r.status == "answered")
        {
            if !target_drifted {
                ans_req.status = "consumed".to_string();
                for sid in &affected {
                    task.reviewed_interruptions.insert(sid.clone());
                }
                task.in_flight_steps.clear();
                task.target_fingerprint = TargetStateFingerprint::default();
                transition_task(&mut task, TaskLifecycleState::Planning)?;
                push_task_event(&mut task, "recovery_consumed_replanning", json!({}));
                self.save(&mut task)?;
                return Ok(task);
            }
        }

        if !affected.is_empty() || target_drifted {
            // Revoke pre-approval on crash or target change.
            task.approve_tools = false;
            task.require_reapproval = true;

            for sid in &affected {
                if let Some(rec) = task.step_results.get_mut(sid) {
                    rec.status = "interrupted".to_string();
                    rec.output = None;
                    if rec.error.is_none() {
                        rec.error = Some("result_not_persisted".to_string());
                    }
                }
            }
            task.in_flight_steps.clear();

            if task.unattended && task.unattended_recoveries < MAX_UNATTENDED_RECOVERIES {
                task.unattended_recoveries += 1;
                for sid in &affected {
                    task.reviewed_interruptions.insert(sid.clone());
                }
                task.target_fingerprint = TargetStateFingerprint::default();
                transition_task(&mut task, TaskLifecycleState::Planning)?;
                let attempt = task.unattended_recoveries;
                push_task_event(
                    &mut task,
                    "unattended_recovery_replan",
                    json!({ "attempt": attempt }),
                );
                self.save(&mut task)?;
                return Ok(task);
            }

            let reason = if target_drifted {
                "target_changed"
            } else {
                "interrupted_execution"
            };
            task.target_fingerprint = fresh_target;
            for req in &mut task.requests {
                if req.status == "pending" {
                    req.status = "superseded".to_string();
                }
            }
            let req_id = format!("recovery-{}", Uuid::new_v4().simple());
            task.requests.push(TaskHumanRequest {
                request_id: req_id.clone(),
                kind: "recovery".to_string(),
                question: format!(
                    "Recovery required ({reason}) for steps {:?}. Verify target state before continuing.",
                    affected.iter().collect::<Vec<_>>()
                ),
                plan_generation: task.plan_generation.clone(),
                status: "pending".to_string(),
                response: None,
                created_at_ms: Utc::now().timestamp_millis(),
            });
            transition_task(&mut task, TaskLifecycleState::AwaitingInput)?;
            push_task_event(
                &mut task,
                "recovery_requested",
                json!({ "reason": reason, "request_id": req_id }),
            );
            self.save(&mut task)?;
            return Ok(task);
        }

        if let Some(pending) = task.requests.iter().find(|r| r.status == "pending") {
            return Err(TaskOrchestratorError::PendingRequest {
                request_id: pending.request_id.clone(),
            });
        }
        task.target_fingerprint = TargetStateFingerprint::default();
        let next = if task.active_plan.is_empty() {
            TaskLifecycleState::Planning
        } else {
            TaskLifecycleState::Running
        };
        transition_task(&mut task, next)?;
        push_task_event(&mut task, "task_resumed", json!({ "state": next }));
        self.save(&mut task)?;
        Ok(task)
    }

    /// Renders a role-scoped compact whiteboard view of the task's step history.
    pub fn render_whiteboard(
        &self,
        task_id: &str,
        role: WhiteboardRole,
        focus_step_id: Option<&str>,
    ) -> Result<Vec<RenderedWhiteboardEntry>, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        let task = self.load(task_id)?;
        let active_ids: HashSet<String> = task.active_plan.iter().map(|s| s.id.clone()).collect();
        let records = Self::whiteboard_records(&task);
        let mut dep_graph: HashMap<String, Vec<String>> = task
            .step_definitions
            .iter()
            .map(|(id, def)| (id.clone(), def.dependencies.clone()))
            .collect();
        for step in &task.active_plan {
            dep_graph.insert(step.id.clone(), step.dependencies.clone());
        }
        Ok(render_whiteboard_for_role_with_deps(
            role,
            &records,
            &active_ids,
            focus_step_id,
            Some(&dep_graph),
        ))
    }

    /// Reads paginated read-only historical observations for a step (`step_details`).
    pub fn step_details(
        &self,
        task_id: &str,
        step_id: &str,
        observation_id: Option<&str>,
        offset: usize,
    ) -> Result<StepDetailsPage, TaskOrchestratorError> {
        let _guard = self.lock.lock();
        let task = self.load(task_id)?;
        let records = Self::whiteboard_records(&task);
        Ok(read_step_details(&records, step_id, observation_id, offset)?)
    }

    fn whiteboard_records(task: &DurableTaskRecord) -> Vec<WhiteboardStepRecord> {
        task.step_results
            .values()
            .map(|r| WhiteboardStepRecord {
                step_id: r.step_id.clone(),
                profile: r.profile.as_str().to_string(),
                description: r.description.clone(),
                status: r.status.clone(),
                error: r.error.clone(),
                dependencies: r.dependencies.clone(),
                skills_assigned: r.skills.clone(),
                uncertain_call_id: r.uncertain_call_id.clone(),
                output: r.output.clone(),
                observations: r.observations.clone(),
            })
            .collect()
    }
}
