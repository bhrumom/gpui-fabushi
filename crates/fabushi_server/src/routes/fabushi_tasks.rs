//! Canonical `/api/v1/fabushi/{tasks,computer/lite,gateway/guardrails}/*` HTTP routes.
//!
//! Backed strictly by per-user Layer-1 [`fabushi_harness::engine::FabushiTaskOrchestrator`],
//! [`fabushi_harness::computer_use::FabushiLiteModeService`], and
//! [`fabushi_harness::gateway::InputGuardrailPreflight`] mounted on [`FabushiServerOps`].

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use fabushi_harness::computer_use::{
    FabushiLiteModeService, LiteModeError, LiteServiceKind, LiteSessionStatus,
};
use fabushi_harness::engine::{
    StartTaskRequest, TargetStateFingerprint, TaskAssessmentProposal, TaskBudgetLimits,
    TaskExecutionMode, TaskOrchestratorError, TaskPlanProposal, TaskStepRecord, WhiteboardRole,
};
use fabushi_harness::gateway::{
    GuardrailCheckResponse, GuardrailError, InputGuardrailConfig,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::server::{AppState, AuthBearer};

#[derive(Debug, Deserialize)]
pub struct StartTaskHttpInput {
    #[serde(default)]
    pub task_id: Option<String>,
    pub query: String,
    #[serde(default)]
    pub mode: TaskExecutionMode,
    pub config_fingerprint: String,
    #[serde(default)]
    pub limits: TaskBudgetLimits,
    #[serde(default)]
    pub approve_tools: bool,
    #[serde(default)]
    pub unattended: bool,
}

#[derive(Debug, Deserialize)]
pub struct PauseTaskHttpInput {
    #[serde(default)]
    pub target_fingerprint: TargetStateFingerprint,
}

#[derive(Debug, Deserialize)]
pub struct ResumeTaskHttpInput {
    pub config_fingerprint: String,
    #[serde(default)]
    pub limits: TaskBudgetLimits,
    #[serde(default)]
    pub target_fingerprint: TargetStateFingerprint,
}

#[derive(Debug, Deserialize)]
pub struct RespondTaskHttpInput {
    pub request_id: String,
    pub response: String,
}

#[derive(Debug, Deserialize)]
pub struct AssessTaskHttpInput {
    pub proposal: TaskAssessmentProposal,
    #[serde(default)]
    pub target_fingerprint: Option<TargetStateFingerprint>,
}

#[derive(Debug, Default, Deserialize)]
pub struct WhiteboardHttpQuery {
    pub role: Option<String>,
    pub focus_step_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct StepDetailsHttpQuery {
    pub step_id: String,
    pub observation_id: Option<String>,
    pub offset: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct LiteStartHttpInput {
    pub session_id: Option<String>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct LiteStatusHttpQuery {
    pub session_id: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct LiteTerminateHttpInput {
    pub status: Option<LiteSessionStatus>,
}

#[derive(Debug, Deserialize)]
pub struct LiteSendHttpInput {
    pub service: String,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub body: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub struct GuardrailCheckHttpInput {
    pub request_body: Value,
    #[serde(default)]
    pub evaluator_verdict: Option<GuardrailCheckResponse>,
}

fn task_err(err: TaskOrchestratorError) -> Response {
    let (status, code) = match &err {
        TaskOrchestratorError::AlreadyExists { .. } => (StatusCode::CONFLICT, "task_already_exists"),
        TaskOrchestratorError::NotFound { .. } => (StatusCode::NOT_FOUND, "task_not_found"),
        TaskOrchestratorError::TerminalTask { .. } => (StatusCode::CONFLICT, "terminal_task"),
        TaskOrchestratorError::InvalidTransition { .. } => (StatusCode::CONFLICT, "invalid_transition"),
        TaskOrchestratorError::ConfigurationChanged => {
            (StatusCode::CONFLICT, "configuration_changed")
        }
        TaskOrchestratorError::InvalidPlan { .. } => {
            (StatusCode::UNPROCESSABLE_ENTITY, "invalid_plan")
        }
        TaskOrchestratorError::BudgetExceeded { .. } => {
            (StatusCode::TOO_MANY_REQUESTS, "budget_exceeded")
        }
        TaskOrchestratorError::PendingRequest { .. } => (StatusCode::CONFLICT, "pending_request"),
        TaskOrchestratorError::InvalidRequest { .. } => (StatusCode::BAD_REQUEST, "invalid_request"),
        TaskOrchestratorError::RecoveryRequired { .. } => {
            (StatusCode::CONFLICT, "recovery_required")
        }
        TaskOrchestratorError::Whiteboard(_) => (StatusCode::BAD_REQUEST, "whiteboard_error"),
        TaskOrchestratorError::Storage(_) => (StatusCode::INTERNAL_SERVER_ERROR, "storage_error"),
    };
    let msg = fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 512);
    (status, Json(json!({ "error": { "code": code, "message": msg } }))).into_response()
}

fn lite_err(err: LiteModeError) -> Response {
    let (status, code) = match &err {
        LiteModeError::SessionAlreadyRunning { .. } => {
            (StatusCode::CONFLICT, "session_already_running")
        }
        LiteModeError::NoActiveSession => (StatusCode::CONFLICT, "no_active_session"),
        LiteModeError::SessionNotFound { .. } => (StatusCode::NOT_FOUND, "session_not_found"),
        LiteModeError::InvalidPath { .. } => (StatusCode::BAD_REQUEST, "invalid_path"),
        LiteModeError::UnknownRoute { .. } => (StatusCode::NOT_FOUND, "unknown_route"),
        LiteModeError::Storage(_) => (StatusCode::INTERNAL_SERVER_ERROR, "storage_error"),
    };
    let msg = fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 512);
    (status, Json(json!({ "error": { "code": code, "message": msg } }))).into_response()
}

fn guardrail_err(err: GuardrailError) -> Response {
    let status = StatusCode::from_u16(err.http_status_code()).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    let code = err.error_code();
    let msg = fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 512);
    (status, Json(json!({ "error": { "code": code, "message": msg } }))).into_response()
}

/// `POST /api/v1/fabushi/tasks/start`
pub async fn tasks_start(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<StartTaskHttpInput>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let req = StartTaskRequest {
        task_id: body.task_id,
        query: body.query,
        mode: body.mode,
        config_fingerprint: body.config_fingerprint,
        limits: body.limits,
        approve_tools: body.approve_tools,
        unattended: body.unattended,
    };
    match ws.ops.tasks().start_task(req) {
        Ok(task) => (StatusCode::CREATED, Json(task)).into_response(),
        Err(err) => task_err(err),
    }
}

/// `GET /api/v1/fabushi/tasks`
pub async fn tasks_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.tasks().list_tasks() {
        Ok(tasks) => (StatusCode::OK, Json(json!({ "tasks": tasks }))).into_response(),
        Err(err) => task_err(err),
    }
}

/// `GET /api/v1/fabushi/tasks/{task_id}`
pub async fn tasks_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.tasks().get_task(&task_id) {
        Ok(task) => (StatusCode::OK, Json(task)).into_response(),
        Err(err) => task_err(err),
    }
}

/// `POST /api/v1/fabushi/tasks/{task_id}/plan`
pub async fn tasks_activate_plan(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
    Json(proposal): Json<TaskPlanProposal>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.tasks().activate_plan(&task_id, proposal) {
        Ok(task) => (StatusCode::OK, Json(task)).into_response(),
        Err(err) => task_err(err),
    }
}

/// `POST /api/v1/fabushi/tasks/{task_id}/schedule`
pub async fn tasks_schedule_batch(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.tasks().schedule_next_batch(&task_id) {
        Ok(batch) => (StatusCode::OK, Json(json!({ "batch": batch }))).into_response(),
        Err(err) => task_err(err),
    }
}

/// `POST /api/v1/fabushi/tasks/{task_id}/step-result`
pub async fn tasks_record_step_result(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
    Json(result): Json<TaskStepRecord>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.tasks().record_step_result(&task_id, result) {
        Ok(task) => (StatusCode::OK, Json(task)).into_response(),
        Err(err) => task_err(err),
    }
}

/// `POST /api/v1/fabushi/tasks/{task_id}/assess`
pub async fn tasks_submit_assessment(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
    Json(body): Json<AssessTaskHttpInput>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws
        .ops
        .tasks()
        .submit_assessment(&task_id, body.proposal, body.target_fingerprint)
    {
        Ok(verdict) => (StatusCode::OK, Json(verdict)).into_response(),
        Err(err) => task_err(err),
    }
}

/// `POST /api/v1/fabushi/tasks/{task_id}/pause`
pub async fn tasks_pause(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
    Json(body): Json<PauseTaskHttpInput>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.tasks().pause_task(&task_id, body.target_fingerprint) {
        Ok(task) => (StatusCode::OK, Json(task)).into_response(),
        Err(err) => task_err(err),
    }
}

/// `POST /api/v1/fabushi/tasks/{task_id}/resume`
pub async fn tasks_resume(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
    Json(body): Json<ResumeTaskHttpInput>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.tasks().resume_task(
        &task_id,
        &body.config_fingerprint,
        body.limits,
        body.target_fingerprint,
    ) {
        Ok(task) => (StatusCode::OK, Json(task)).into_response(),
        Err(err) => task_err(err),
    }
}

/// `POST /api/v1/fabushi/tasks/{task_id}/stop`
pub async fn tasks_stop(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.tasks().stop_task(&task_id) {
        Ok(task) => (StatusCode::OK, Json(task)).into_response(),
        Err(err) => task_err(err),
    }
}

/// `POST /api/v1/fabushi/tasks/{task_id}/respond`
pub async fn tasks_respond(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
    Json(body): Json<RespondTaskHttpInput>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws
        .ops
        .tasks()
        .respond_request(&task_id, &body.request_id, &body.response)
    {
        Ok(task) => (StatusCode::OK, Json(task)).into_response(),
        Err(err) => task_err(err),
    }
}

/// `GET /api/v1/fabushi/tasks/{task_id}/whiteboard`
pub async fn tasks_whiteboard(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
    Query(q): Query<WhiteboardHttpQuery>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let role = match q.role.as_deref().unwrap_or("planner").to_ascii_lowercase().as_str() {
        "executor" => WhiteboardRole::Executor,
        "assessor" => WhiteboardRole::Assessor,
        _ => WhiteboardRole::Planner,
    };
    match ws
        .ops
        .tasks()
        .render_whiteboard(&task_id, role, q.focus_step_id.as_deref())
    {
        Ok(entries) => (StatusCode::OK, Json(json!({ "role": role, "entries": entries }))).into_response(),
        Err(err) => task_err(err),
    }
}

/// `GET /api/v1/fabushi/tasks/{task_id}/step-details`
pub async fn tasks_step_details(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
    Query(q): Query<StepDetailsHttpQuery>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.tasks().step_details(
        &task_id,
        &q.step_id,
        q.observation_id.as_deref(),
        q.offset.unwrap_or(0),
    ) {
        Ok(page) => (StatusCode::OK, Json(page)).into_response(),
        Err(err) => task_err(err),
    }
}

/// `GET /api/v1/fabushi/computer/lite/tools`
pub async fn lite_tools(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let _ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    (StatusCode::OK, Json(FabushiLiteModeService::tools_catalog())).into_response()
}

/// `POST /api/v1/fabushi/computer/lite/sessions/start`
pub async fn lite_session_start(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<LiteStartHttpInput>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws
        .ops
        .lite_mode()
        .start_session(body.session_id.as_deref(), body.force)
    {
        Ok(sess) => (StatusCode::CREATED, Json(sess)).into_response(),
        Err(err) => lite_err(err),
    }
}

/// `GET /api/v1/fabushi/computer/lite/sessions/status`
pub async fn lite_session_status(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<LiteStatusHttpQuery>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws
        .ops
        .lite_mode()
        .session_status(q.session_id.as_deref(), q.limit.unwrap_or(20))
    {
        Ok(sess) => (StatusCode::OK, Json(sess)).into_response(),
        Err(err) => lite_err(err),
    }
}

/// `POST /api/v1/fabushi/computer/lite/sessions/terminate`
pub async fn lite_session_terminate(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<LiteTerminateHttpInput>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let final_st = body.status.unwrap_or(LiteSessionStatus::Succeeded);
    match ws.ops.lite_mode().terminate_active_session(final_st) {
        Ok(sess) => (StatusCode::OK, Json(sess)).into_response(),
        Err(err) => lite_err(err),
    }
}

/// `POST /api/v1/fabushi/computer/lite/send`
pub async fn lite_send(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<LiteSendHttpInput>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let Some(svc) = LiteServiceKind::parse(&body.service) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": { "code": "invalid_service", "message": "service must be computer, browser, or terminal" } })),
        )
            .into_response();
    };
    match ws.ops.lite_mode().record_request(
        svc,
        &body.method,
        &body.path,
        body.body.as_ref(),
        Some(200),
        1,
        None,
    ) {
        Ok((session, entry)) => (
            StatusCode::OK,
            Json(json!({
                "session_id": session.session_id,
                "seq": entry.seq,
                "service": entry.service,
                "method": entry.method,
                "path": entry.path,
                "route": entry.route,
                "mutating": entry.mutating,
                "status_code": entry.status_code.unwrap_or(200),
            })),
        )
            .into_response(),
        Err(err) => lite_err(err),
    }
}

/// `GET /api/v1/fabushi/gateway/guardrails/status`
pub async fn guardrails_status(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    (StatusCode::OK, Json(ws.ops.input_guardrails().status())).into_response()
}

/// `POST /api/v1/fabushi/gateway/guardrails/configure`
pub async fn guardrails_configure(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(cfg): Json<InputGuardrailConfig>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.input_guardrails().configure(cfg) {
        Ok(()) => (StatusCode::OK, Json(ws.ops.input_guardrails().status())).into_response(),
        Err(err) => guardrail_err(err),
    }
}

/// `POST /api/v1/fabushi/gateway/guardrails/stop`
pub async fn guardrails_stop(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    ws.ops.input_guardrails().stop_service_keep_policy();
    (StatusCode::OK, Json(ws.ops.input_guardrails().status())).into_response()
}

/// `POST /api/v1/fabushi/gateway/guardrails/disable`
pub async fn guardrails_disable(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    ws.ops.input_guardrails().disable_checks();
    (StatusCode::OK, Json(ws.ops.input_guardrails().status())).into_response()
}

/// `POST /api/v1/fabushi/gateway/guardrails/check`
pub async fn guardrails_check(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<GuardrailCheckHttpInput>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let guardrails = Arc::clone(ws.ops.input_guardrails());
    let result = if let Some(verdict) = body.evaluator_verdict {
        guardrails
            .check_request_with(&body.request_body, |_| async move { Ok(verdict) })
            .await
    } else {
        guardrails
            .check_request_with(&body.request_body, |text| {
                let g = Arc::clone(&guardrails);
                async move { g.call_http_check(&text).await }
            })
            .await
    };
    match result {
        Ok(()) => (StatusCode::OK, Json(json!({ "status": "passed" }))).into_response(),
        Err(err) => guardrail_err(err),
    }
}
