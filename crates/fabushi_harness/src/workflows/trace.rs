//! Trace construction, error-policy handling, and report building helpers for [`super::runtime::DurableWorkflowEngine`].

use serde_json::{Value, json};

use crate::workflows::expr::redact_secrets_in_str;
use crate::workflows::model::{
    DurableWorkflow, FABUSHI_INTERNAL_RUNTIME, FlowNode, NodeExecutionTrace, TakeoverRequest,
    WorkflowRunReport, WorkflowRunState,
};
use crate::workflows::ops::RunNodeTelemetry;
use crate::workflows::runtime::WorkflowAiDriver;

pub(crate) fn make_skipped_trace(node: &FlowNode, start_ms: i64, end_ms: i64) -> NodeExecutionTrace {
    NodeExecutionTrace {
        node_id: node.id.clone(),
        node_kind: node.kind.kind_name().to_string(),
        status: "skipped".to_string(),
        started_at_ms: start_ms,
        finished_at_ms: end_ms,
        duration_ms: end_ms.saturating_sub(start_ms).max(0) as u64,
        attempts: 0,
        exit_code: None,
        stdout_preview: None,
        stderr_preview: None,
        output: None,
        screenshot_path: None,
        checkpoint_reason: None,
        error: None,
        llm_tokens_used: 0,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn make_script_skipped_trace(
    node: &FlowNode,
    start_ms: i64,
    end_ms: i64,
    attempts: u32,
    telemetry: RunNodeTelemetry,
    reason: String,
    output: Value,
) -> NodeExecutionTrace {
    NodeExecutionTrace {
        node_id: node.id.clone(),
        node_kind: node.kind.kind_name().to_string(),
        status: "skipped".to_string(),
        started_at_ms: start_ms,
        finished_at_ms: end_ms,
        duration_ms: end_ms.saturating_sub(start_ms).max(0) as u64,
        attempts,
        exit_code: telemetry.exit_code,
        stdout_preview: telemetry.stdout_preview,
        stderr_preview: telemetry.stderr_preview,
        output: Some(output),
        screenshot_path: telemetry.screenshot_path,
        checkpoint_reason: Some(reason),
        error: None,
        llm_tokens_used: 0,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_skipped_run_outcome(
    state: &mut WorkflowRunState,
    node: &FlowNode,
    node_start_ms: i64,
    node_end_ms: i64,
    attempts: u32,
    telemetry: RunNodeTelemetry,
    reason: String,
    safe_output: Value,
) {
    state.skipped_nodes.push(node.id.clone());
    state.traces.push(make_script_skipped_trace(
        node,
        node_start_ms,
        node_end_ms,
        attempts,
        telemetry,
        reason,
        safe_output.clone(),
    ));
    state.step_outputs.insert(node.id.clone(), safe_output);
    state.status = crate::workflows::model::WorkflowRunStatus::Skipped;
    state.finished_at_ms = Some(node_end_ms);
    state.updated_at_ms = node_end_ms;
}

pub(crate) fn make_completed_trace(
    node: &FlowNode,
    start_ms: i64,
    end_ms: i64,
    attempts: u32,
    telemetry: RunNodeTelemetry,
    output: Value,
    tokens_used: u64,
) -> NodeExecutionTrace {
    NodeExecutionTrace {
        node_id: node.id.clone(),
        node_kind: node.kind.kind_name().to_string(),
        status: "completed".to_string(),
        started_at_ms: start_ms,
        finished_at_ms: end_ms,
        duration_ms: end_ms.saturating_sub(start_ms).max(0) as u64,
        attempts,
        exit_code: telemetry.exit_code,
        stdout_preview: telemetry.stdout_preview,
        stderr_preview: telemetry.stderr_preview,
        output: Some(output),
        screenshot_path: telemetry.screenshot_path,
        checkpoint_reason: None,
        error: None,
        llm_tokens_used: tokens_used,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn make_paused_trace(
    node: &FlowNode,
    status: &str,
    start_ms: i64,
    end_ms: i64,
    attempts: u32,
    telemetry: RunNodeTelemetry,
    screenshot_override: Option<String>,
    reason: String,
    error: Option<String>,
) -> NodeExecutionTrace {
    NodeExecutionTrace {
        node_id: node.id.clone(),
        node_kind: node.kind.kind_name().to_string(),
        status: status.to_string(),
        started_at_ms: start_ms,
        finished_at_ms: end_ms,
        duration_ms: end_ms.saturating_sub(start_ms).max(0) as u64,
        attempts,
        exit_code: telemetry.exit_code,
        stdout_preview: telemetry.stdout_preview,
        stderr_preview: telemetry.stderr_preview,
        output: None,
        screenshot_path: screenshot_override.or(telemetry.screenshot_path),
        checkpoint_reason: Some(reason),
        error,
        llm_tokens_used: 0,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn make_error_trace(
    node: &FlowNode,
    status: &str,
    start_ms: i64,
    end_ms: i64,
    attempts: u32,
    telemetry: RunNodeTelemetry,
    output: Option<Value>,
    safe_err: String,
) -> NodeExecutionTrace {
    NodeExecutionTrace {
        node_id: node.id.clone(),
        node_kind: node.kind.kind_name().to_string(),
        status: status.to_string(),
        started_at_ms: start_ms,
        finished_at_ms: end_ms,
        duration_ms: end_ms.saturating_sub(start_ms).max(0) as u64,
        attempts,
        exit_code: telemetry.exit_code,
        stdout_preview: telemetry.stdout_preview,
        stderr_preview: telemetry.stderr_preview,
        output,
        screenshot_path: telemetry.screenshot_path,
        checkpoint_reason: None,
        error: Some(safe_err),
        llm_tokens_used: 0,
    }
}

pub(crate) fn make_error_takeover_request(
    state: &WorkflowRunState,
    node: &FlowNode,
    safe_err: &str,
    screenshot_path: Option<String>,
) -> TakeoverRequest {
    TakeoverRequest {
        run_id: state.run_id.clone(),
        node_id: node.id.clone(),
        reason: format!(
            "Node `{}` failed and paused for human intervention: {safe_err}",
            node.id
        ),
        page_url: None,
        remote_stream_hint: None,
        checkpoint_kind: Some("error_intervention".to_string()),
        screenshot_path,
        step_index: None,
    }
}

pub(crate) fn make_continued_error_output(safe_err: &str) -> Value {
    json!({ "ok": false, "error": safe_err })
}

pub(crate) async fn maybe_attach_self_heal_proposal(
    ai_driver: Option<&dyn WorkflowAiDriver>,
    workflow: &DurableWorkflow,
    node: &FlowNode,
    state: &mut WorkflowRunState,
    safe_err: &str,
    touched_secrets: &[String],
) {
    if state.strict_zero_token
        || state.dry_run
        || !workflow.self_heal.enabled
        || workflow.self_heal.max_attempts == 0
        || !node.kind.is_zero_token()
    {
        return;
    }
    let Some(ai) = ai_driver else {
        return;
    };
    match ai.propose_self_heal_patch(workflow, node, safe_err).await {
        Ok(mut proposal) => {
            proposal.requires_approval = workflow.self_heal.require_approval;
            proposal.error_summary =
                redact_secrets_in_str(&proposal.error_summary, touched_secrets);
            proposal.rationale = redact_secrets_in_str(&proposal.rationale, touched_secrets);
            state.llm_tokens_used = state
                .llm_tokens_used
                .saturating_add(proposal.llm_tokens_used);
            state.self_heal_proposal = Some(proposal);
        }
        Err(heal_err) => {
            let safe_heal_err = redact_secrets_in_str(&heal_err, touched_secrets);
            tracing::warn!(
                run_id = %state.run_id,
                node_id = %node.id,
                error = %safe_heal_err,
                "self-heal patch proposal failed"
            );
            state.last_error = Some(format!(
                "{safe_err} (self-heal proposal failed: {safe_heal_err})"
            ));
        }
    }
}

pub(crate) fn build_report(
    state: WorkflowRunState,
    steps_executed: usize,
    steps_replayed_from_checkpoint: usize,
) -> WorkflowRunReport {
    let end_ms = state.finished_at_ms.unwrap_or(state.updated_at_ms);
    let duration_ms = if state.started_at_ms > 0 {
        end_ms.saturating_sub(state.started_at_ms).max(0) as u64
    } else {
        0
    };
    WorkflowRunReport {
        run_id: state.run_id,
        workflow_id: state.workflow_id,
        runtime: FABUSHI_INTERNAL_RUNTIME.to_string(),
        status: state.status,
        dry_run: state.dry_run,
        trigger_source: state.trigger_source,
        llm_tokens_used: state.llm_tokens_used,
        steps_executed,
        steps_skipped: state.skipped_nodes.len(),
        steps_replayed_from_checkpoint,
        started_at_ms: state.started_at_ms,
        finished_at_ms: state.finished_at_ms,
        duration_ms,
        step_outputs: state.step_outputs,
        traces: state.traces,
        pending_takeover: state.pending_takeover,
        pending_approval_reason: state.pending_approval_reason,
        pending_event_key: state.pending_event_key,
        resume_after_ms: state.resume_after_ms,
        next_run_at_ms: None,
        error: state.last_error,
        self_heal_proposal: state.self_heal_proposal,
    }
}
