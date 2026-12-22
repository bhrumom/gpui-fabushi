//! Plan DAG validation, completed-step reuse eligibility, and tool-free Assessor
//! evidence-grounded completion gating (2x correction + 1x dropped-step restoration).

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;

use chrono::Utc;
use serde_json::{Value, json};

use super::task_types::{
    AssessmentFeedback, AssessmentVerdict, DurableTaskRecord, EvidenceCitation,
    MAX_ASSESSMENT_CORRECTIONS, MAX_PLAN_STEP_SKILLS, RequirementOutcomeStatus,
    TargetStateFingerprint, TaskAssessmentProposal, TaskAuditEvent, TaskLifecycleState,
    TaskOrchestratorError, TaskPlanStep, TaskStepProfile,
};
use super::task_whiteboard::is_non_evidence_tool;

pub(super) fn push_task_event(task: &mut DurableTaskRecord, kind: &str, payload: Value) {
    let seq = task.events.last().map_or(1, |e| e.seq.saturating_add(1));
    task.events.push(TaskAuditEvent {
        seq,
        kind: kind.to_string(),
        payload,
        timestamp_ms: Utc::now().timestamp_millis(),
    });
}

pub(super) fn transition_task(
    task: &mut DurableTaskRecord,
    next: TaskLifecycleState,
) -> Result<(), TaskOrchestratorError> {
    if task.status.is_terminal() {
        return Err(TaskOrchestratorError::TerminalTask {
            task_id: task.task_id.clone(),
            state: task.status,
        });
    }
    if !task.status.can_transition_to(next) {
        return Err(TaskOrchestratorError::InvalidTransition {
            from: task.status,
            to: next,
        });
    }
    task.status = next;
    Ok(())
}

pub(super) fn validate_and_resolve_plan(
        task: &DurableTaskRecord,
        steps: &[TaskPlanStep],
    ) -> Result<Vec<TaskPlanStep>, TaskOrchestratorError> {
        let mut seen_ids = HashSet::new();
        let mut resolved = Vec::with_capacity(steps.len());
        let prev_failed: HashSet<(String, TaskStepProfile)> = task
            .active_plan
            .iter()
            .filter_map(|s| {
                let res = task.step_results.get(&s.id)?;
                (res.status == "failed").then_some((res.description.clone(), res.profile))
            })
            .collect();

        for raw in steps {
            let id = raw.id.trim().to_string();
            if id.is_empty() || !seen_ids.insert(id.clone()) {
                return Err(TaskOrchestratorError::InvalidPlan {
                    code: "invalid_or_duplicate_step_id".to_string(),
                    message: format!("invalid or duplicate step id `{id}`"),
                });
            }
            if raw.reuse {
                if !is_step_reusable(task, &id) {
                    return Err(TaskOrchestratorError::InvalidPlan {
                        code: "invalid_result_reuse".to_string(),
                        message: format!("step `{id}` is not eligible for reuse"),
                    });
                }
                let prev_def = task.step_definitions.get(&id).expect("checked reusable");
                resolved.push(TaskPlanStep {
                    id,
                    description: prev_def.description.clone(),
                    profile: prev_def.profile,
                    dependencies: raw.dependencies.clone(),
                    reuse: true,
                    skills: prev_def.skills.clone(),
                });
            } else {
                if task.step_results.contains_key(&id) {
                    return Err(TaskOrchestratorError::InvalidPlan {
                        code: "step_id_already_attempted".to_string(),
                        message: format!("non-reused step `{id}` was already attempted"),
                    });
                }
                let desc = raw.description.trim().to_string();
                let Some(profile) = raw.profile else {
                    return Err(TaskOrchestratorError::InvalidPlan {
                        code: "missing_profile".to_string(),
                        message: format!("step `{id}` requires a profile"),
                    });
                };
                if desc.is_empty() {
                    return Err(TaskOrchestratorError::InvalidPlan {
                        code: "missing_description".to_string(),
                        message: format!("step `{id}` requires a description"),
                    });
                }
                if raw.skills.len() > MAX_PLAN_STEP_SKILLS {
                    return Err(TaskOrchestratorError::InvalidPlan {
                        code: "too_many_skills".to_string(),
                        message: format!("step `{id}` assigns more than {MAX_PLAN_STEP_SKILLS} skills"),
                    });
                }
                if prev_failed.contains(&(desc.clone(), profile)) {
                    return Err(TaskOrchestratorError::InvalidPlan {
                        code: "unchanged_failed_plan".to_string(),
                        message: format!("step `{id}` repeats an already-failed step verbatim"),
                    });
                }
                resolved.push(TaskPlanStep {
                    id,
                    description: desc,
                    profile: Some(profile),
                    dependencies: raw.dependencies.clone(),
                    reuse: false,
                    skills: raw.skills.clone(),
                });
            }
        }

        if !task.active_plan.is_empty()
            && resolved.iter().all(|s| s.reuse)
            && task.reviewed_interruptions.is_empty()
        {
            return Err(TaskOrchestratorError::InvalidPlan {
                code: "unchanged_plan".to_string(),
                message: "replacement plan cannot reuse all steps with zero new work".to_string(),
            });
        }

        // Validate dependencies & DAG acyclicity via Kahn's algorithm.
        let mut indegree: HashMap<&str, usize> = HashMap::new();
        let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
        for s in &resolved {
            let mut dep_seen = HashSet::new();
            for dep in &s.dependencies {
                if dep == &s.id || !seen_ids.contains(dep) || !dep_seen.insert(dep.as_str()) {
                    return Err(TaskOrchestratorError::InvalidPlan {
                        code: "invalid_dependency".to_string(),
                        message: format!("step `{}` has invalid dependency `{dep}`", s.id),
                    });
                }
                dependents.entry(dep.as_str()).or_default().push(s.id.as_str());
            }
            indegree.insert(s.id.as_str(), dep_seen.len());
        }
        let mut queue: VecDeque<&str> = indegree
            .iter()
            .filter_map(|(&id, &deg)| (deg == 0).then_some(id))
            .collect();
        let mut visited = 0usize;
        while let Some(cur) = queue.pop_front() {
            visited += 1;
            if let Some(children) = dependents.get(cur) {
                for &child in children {
                    if let Some(d) = indegree.get_mut(child) {
                        *d -= 1;
                        if *d == 0 {
                            queue.push_back(child);
                        }
                    }
                }
            }
        }
        if visited != resolved.len() {
            return Err(TaskOrchestratorError::InvalidPlan {
                code: "cycle_detected".to_string(),
                message: "plan dependencies contain a cycle".to_string(),
            });
        }
        Ok(resolved)
    }

pub(super) fn is_step_reusable(task: &DurableTaskRecord, step_id: &str) -> bool {
        if !task.step_definitions.contains_key(step_id) {
            return false;
        }
        let Some(rec) = task.step_results.get(step_id) else {
            return false;
        };
        if rec.status != "completed"
            || rec.error.is_some()
            || rec.uncertain_call_id.is_some()
            || !rec.pending_operation_ids.is_empty()
        {
            return false;
        }
        let Some(out) = &rec.output else {
            return false;
        };
        if out.status != "completed" || out.evidence.is_empty() {
            return false;
        }
        let valid_obs: HashSet<&str> = rec
            .observations
            .iter()
            .filter(|o| !is_non_evidence_tool(&o.tool) && artifacts_exist(&o.artifacts))
            .map(|o| o.observation_id.as_str())
            .collect();
        out.evidence.iter().all(|eid| valid_obs.contains(eid.as_str()))
    }

pub(super) fn artifacts_exist(paths: &[String]) -> bool {
        paths.iter().all(|p| Path::new(p).exists())
    }


    /// Evaluates a tool-free Assessor proposal against strict evidence-grounded completion rules.
pub(super) fn evaluate_assessment_on_task(
    task: &mut DurableTaskRecord,
    mut proposal: TaskAssessmentProposal,
    rest_target: Option<TargetStateFingerprint>,
) -> Result<AssessmentVerdict, TaskOrchestratorError> {
        if task.status.is_terminal() {
            return Err(TaskOrchestratorError::TerminalTask {
                task_id: task.task_id.clone(),
                state: task.status,
            });
        }
        if let Some(req) = task.requests.iter().find(|r| r.status == "pending") {
            return Err(TaskOrchestratorError::PendingRequest {
                request_id: req.request_id.clone(),
            });
        }
        let active_ids: HashSet<&str> = task.active_plan.iter().map(|s| s.id.as_str()).collect();
        let all_completed = !task.active_plan.is_empty()
            && task.active_plan.iter().all(|s| {
                task.step_results
                    .get(&s.id)
                    .is_some_and(|r| r.status == "completed" && r.uncertain_call_id.is_none())
            });
        if !all_completed {
            return Ok(AssessmentVerdict::NeedsReplan {
                reason: "not all active plan steps are cleanly completed".to_string(),
            });
        }

        let eligible_active = eligible_evidence(task, Some(&active_ids));
        let expected_ids: Vec<String> = (1..=task.requirements.len())
            .map(|i| format!("r{i}"))
            .collect();
        let expected_set: HashSet<&str> = expected_ids.iter().map(String::as_str).collect();
        let got_set: HashSet<&str> = proposal
            .outcomes
            .iter()
            .map(|o| o.requirement_id.as_str())
            .collect();

        let mut gaps: Vec<String> = Vec::new();
        let mut missing_evidence_reqs = Vec::new();
        let mut rejected_citations = Vec::new();
        if proposal.outcomes.len() != expected_ids.len() || got_set != expected_set {
            gaps.push("requirement_coverage".to_string());
        }
        let mut has_unmet = false;
        for outcome in &proposal.outcomes {
            if outcome.status != RequirementOutcomeStatus::Satisfied {
                has_unmet = true;
            } else {
                if outcome.evidence.is_empty() {
                    missing_evidence_reqs.push(outcome.requirement_id.clone());
                }
                for cite in &outcome.evidence {
                    if !eligible_active.contains(cite) {
                        rejected_citations.push(cite.clone());
                    }
                }
            }
        }
        if has_unmet {
            gaps.push("unmet_requirement".to_string());
        }
        if !missing_evidence_reqs.is_empty() {
            gaps.push("missing_evidence".to_string());
        }
        if !rejected_citations.is_empty() {
            gaps.push("unsupported_evidence".to_string());
        }

        if gaps.is_empty() {
            for (idx, outcome) in proposal.outcomes.iter_mut().enumerate() {
                if let Some(req_text) = task.requirements.get(idx) {
                    outcome.requirement = req_text.clone();
                }
            }
            task.final_assessment = Some(proposal.clone());
            task.assessment_feedback = None;
            transition_task(task, TaskLifecycleState::Succeeded)?;
            push_task_event(task, "task_succeeded", json!({ "conclusion": proposal.conclusion }));
                return Ok(AssessmentVerdict::Succeeded {
                final_assessment: proposal,
            });
        }

        if has_unmet {
            task.assessment_feedback = None;
            transition_task(task, TaskLifecycleState::Planning)?;
            let reason = format!("unmet_requirement: {}", gaps.join(", "));
            push_task_event(task, "assessment_replan", json!({ "gaps": gaps }));
                return Ok(AssessmentVerdict::NeedsReplan { reason });
        }

        let feedback = AssessmentFeedback {
            completion_gaps: gaps.clone(),
            expected_requirement_ids: expected_ids,
            missing_evidence_requirements: missing_evidence_reqs,
            rejected_citations: rejected_citations.clone(),
            eligible_citations: eligible_active.into_iter().collect(),
        };

        if task.assessment_corrections < MAX_ASSESSMENT_CORRECTIONS {
            task.assessment_corrections += 1;
            let attempt = task.assessment_corrections;
            task.assessment_feedback = Some(feedback.clone());
            push_task_event(
                task,
                "assessment_correction_requested",
                json!({ "attempt": attempt, "gaps": gaps }),
            );
            return Ok(AssessmentVerdict::RequestCorrection { attempt, feedback });
        }

        // One-time automatic restoration of valid dropped steps if every rejected citation
        // belongs to a previously completed reusable step omitted from the active plan.
        if gaps == ["unsupported_evidence"] && !task.evidence_recovery_used {
            let eligible_all = eligible_evidence(task, None);
            let mut restorable: BTreeSet<String> = BTreeSet::new();
            let all_restorable = !rejected_citations.is_empty()
                && rejected_citations.iter().all(|c| {
                    if !active_ids.contains(c.step_id.as_str())
                        && eligible_all.contains(c)
                        && is_step_reusable(task, &c.step_id)
                    {
                        restorable.insert(c.step_id.clone());
                        true
                    } else {
                        false
                    }
                });
            if all_restorable && !restorable.is_empty() {
                let mut restored_ids = Vec::new();
                for sid in restorable {
                    if let Some(def) = task.step_definitions.get(&sid).cloned() {
                        let mut reused = def;
                        reused.reuse = true;
                        task.active_plan.push(reused);
                        restored_ids.push(sid);
                    }
                }
                task.evidence_recovery_used = true;
                task.assessment_feedback = None;
                push_task_event(
                    task,
                    "evidence_steps_restored",
                    json!({ "restored": restored_ids }),
                );
                return Ok(AssessmentVerdict::RestoredDroppedSteps {
                    restored_step_ids: restored_ids,
                });
            }
        }

        task.assessment_feedback = Some(feedback.clone());
        if let Some(tf) = rest_target {
            task.target_fingerprint = tf;
        }
        let target_state = if task.unattended {
            TaskLifecycleState::Failed
        } else {
            TaskLifecycleState::Paused
        };
        transition_task(task, target_state)?;
        push_task_event(
            task,
            "assessment_evidence_invalid",
            json!({ "state": target_state }),
        );
        Ok(AssessmentVerdict::EvidenceInvalid {
            state: target_state,
            feedback,
        })
    }


pub(super) fn eligible_evidence(
        task: &DurableTaskRecord,
        active_filter: Option<&HashSet<&str>>,
    ) -> BTreeSet<EvidenceCitation> {
        let mut out = BTreeSet::new();
        for (sid, rec) in &task.step_results {
            if let Some(filter) = active_filter {
                if !filter.contains(sid.as_str()) {
                    continue;
                }
            }
            if rec.status != "completed"
                || rec.error.is_some()
                || rec.uncertain_call_id.is_some()
                || !rec.pending_operation_ids.is_empty()
                || rec.output.as_ref().is_none_or(|o| o.status != "completed")
            {
                continue;
            }
            for obs in &rec.observations {
                if !is_non_evidence_tool(&obs.tool) && artifacts_exist(&obs.artifacts) {
                    out.insert(EvidenceCitation {
                        step_id: sid.clone(),
                        observation_id: obs.observation_id.clone(),
                    });
                }
            }
        }
        out
    }

