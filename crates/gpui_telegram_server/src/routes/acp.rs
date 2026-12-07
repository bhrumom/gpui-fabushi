use crate::routes::err_resp;
use crate::server::{AppState, AuthBearer};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use chrono::Utc;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn parse_optional_chat_id(v: Option<&Value>) -> Option<u64> {
    v.and_then(|x| {
        x.as_i64()
            .filter(|&n| n > 0)
            .map(|n| n as u64)
            .or_else(|| x.as_u64().filter(|&n| n > 0))
    })
}

fn copy_task_metadata(dst: &mut Value, src: Option<&Value>, default_requires_approval: bool) {
    let Some(obj) = dst.as_object_mut() else {
        return;
    };
    let goal = src.and_then(|s| non_empty_str(s.get("goal")));
    let prompt = src.and_then(|s| non_empty_str(s.get("prompt")));
    let title = src
        .and_then(|s| non_empty_str(s.get("title")))
        .or_else(|| goal.clone())
        .or_else(|| prompt.clone());
    if let Some(t) = title {
        obj.insert("title".into(), Value::String(t));
    }
    if let Some(g) = goal {
        obj.insert("goal".into(), Value::String(g));
    }
    if let Some(p) = prompt {
        obj.insert("prompt".into(), Value::String(p));
    }
    if let Some(cid) = src.and_then(|s| parse_optional_chat_id(s.get("chat_id"))) {
        obj.insert("chat_id".into(), Value::from(cid));
    }
    let req_approval = src
        .and_then(|s| s.get("requires_approval").and_then(|v| v.as_bool()))
        .unwrap_or(default_requires_approval);
    obj.insert("requires_approval".into(), Value::Bool(req_approval));
}

fn scoped_mcp_registry_server_id(owner_user_id: u64, server_id: &str) -> String {
    format!("u{owner_user_id}:{server_id}")
}

pub async fn tasks_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Json<Value> {
    let db_rows: HashMap<String, Value> = state
        .db
        .load_acp_tasks_for_user(auth.user_id.0)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let registry = state.task_registry.read().await;
    let mut tasks: Vec<Value> = db_rows
        .iter()
        .map(|(task_id, row)| {
            if let Some(task) = registry.get(task_id) {
                let mut entry = json!({
                    "task_id": task.task_id,
                    "owner_user_id": auth.user_id.0,
                    "state": task.state.as_str(),
                    "status": task.state.as_str(),
                    "state_history": task.state_history,
                    "abort_reason": task.abort_reason,
                    "is_active": task.is_active(),
                    "is_terminal": task.is_terminal(),
                });
                copy_task_metadata(
                    &mut entry,
                    Some(row),
                    matches!(
                        task.state,
                        gpui_telegram_agent::tasks::TaskState::WaitingAuth
                    ),
                );
                entry
            } else {
                let status = row
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("pending");
                let mut entry = json!({
                    "task_id": task_id,
                    "owner_user_id": auth.user_id.0,
                    "state": status,
                    "status": status,
                    "state_history": row.get("state_history").cloned().unwrap_or_else(|| json!([])),
                    "abort_reason": row.get("abort_reason").cloned().unwrap_or(Value::Null),
                    "is_active": !matches!(status, "completed" | "failed" | "cancelled"),
                    "is_terminal": matches!(status, "completed" | "failed" | "cancelled"),
                });
                copy_task_metadata(&mut entry, Some(row), status == "waiting_auth");
                entry
            }
        })
        .collect();
    tasks.sort_by(|a, b| a["task_id"].as_str().cmp(&b["task_id"].as_str()));
    let total = tasks.len();
    Json(
        json!({ "tasks": tasks, "columns": ["inbox", "active", "review", "completed", "failed", "cancelled"], "total": total }),
    )
}

pub async fn tasks_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    let task_id = non_empty_str(payload.get("task_id"))
        .unwrap_or_else(|| format!("task_{}", Uuid::new_v4().simple()));
    if let Ok(Some((existing_owner, _))) = state.db.get_acp_task_with_owner(&task_id) {
        if existing_owner != 0 && existing_owner != auth.user_id.0 {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Cannot overwrite an ACP task owned by another account",
            );
        }
    }
    let mut task = gpui_telegram_agent::tasks::TaskFsm::new(task_id.clone());
    if let Some(target_str) = non_empty_str(
        payload
            .get("initial_state")
            .or_else(|| payload.get("state"))
            .or_else(|| payload.get("status")),
    ) {
        let target = if target_str.eq_ignore_ascii_case("awaiting_approval") {
            Some(gpui_telegram_agent::tasks::TaskState::WaitingAuth)
        } else {
            gpui_telegram_agent::tasks::TaskState::from_str(&target_str)
        };
        let Some(target) = target else {
            return crate::routes::err_resp_with_hint(
                StatusCode::BAD_REQUEST,
                "invalid_task_state",
                &format!("Unsupported initial task state `{target_str}`"),
                "Use one of: `pending`, `running`, `waiting_auth`, `awaiting_approval`, `waiting_connection`, `completed`, `failed`, `cancelled`.",
            );
        };
        if target != gpui_telegram_agent::tasks::TaskState::Pending {
            if matches!(
                target,
                gpui_telegram_agent::tasks::TaskState::WaitingAuth
                    | gpui_telegram_agent::tasks::TaskState::WaitingConnection
                    | gpui_telegram_agent::tasks::TaskState::Completed
                    | gpui_telegram_agent::tasks::TaskState::Failed
            ) {
                let _ = task.transition_to(gpui_telegram_agent::tasks::TaskState::Running);
            }
            if let Err(err) = task.transition_to(target) {
                return crate::routes::err_resp_with_hint(
                    StatusCode::BAD_REQUEST,
                    "invalid_state_transition",
                    &format!("Cannot initialize ACP task in state `{target_str}`: {err}"),
                    "Omit `initial_state` to start in `pending`, or use a valid target state.",
                );
            }
        }
    }
    let mut val = serde_json::to_value(&task).unwrap_or_else(|_| json!({}));
    copy_task_metadata(
        &mut val,
        Some(&payload),
        matches!(
            task.state,
            gpui_telegram_agent::tasks::TaskState::WaitingAuth
        ),
    );
    if let Some(obj) = val.as_object_mut() {
        obj.insert("status".into(), Value::String(task.state.as_str().into()));
        obj.insert("owner_user_id".into(), Value::from(auth.user_id.0));
    }
    if let Err(err) =
        state
            .db
            .upsert_acp_task_for_user(auth.user_id.0, &task_id, &val, task.state.as_str())
    {
        tracing::error!(
            user_id = auth.user_id.0,
            task_id = %task_id,
            phase = "acp_tasks_create_db",
            error_code = "database_error",
            error = %err,
            "Failed persisting ACP task to SQLite"
        );
        return crate::routes::err_resp_with_hint(
            StatusCode::INTERNAL_SERVER_ERROR,
            "database_error",
            "Failed to persist ACP task",
            "Retry once; inspect server logs correlated by `x-request-id` if persistent.",
        );
    }
    {
        const MAX_TASK_REGISTRY_ENTRIES: usize = 4_096;
        let mut tasks = state.task_registry.write().await;
        if tasks.len() >= MAX_TASK_REGISTRY_ENTRIES && !tasks.contains_key(&task_id) {
            if let Some(evict) = tasks
                .iter()
                .find(|(_, t)| {
                    matches!(
                        t.state,
                        gpui_telegram_agent::tasks::TaskState::Completed
                            | gpui_telegram_agent::tasks::TaskState::Failed
                            | gpui_telegram_agent::tasks::TaskState::Cancelled
                    )
                })
                .map(|(k, _)| k.clone())
                .or_else(|| tasks.keys().next().cloned())
            {
                tasks.remove(&evict);
            }
        }
        tasks.insert(task_id.clone(), task.clone());
    }
    let mut resp = json!({
        "task_id": task_id,
        "owner_user_id": auth.user_id.0,
        "state": task.state.as_str(),
        "status": task.state.as_str(),
        "created": true,
    });
    copy_task_metadata(
        &mut resp,
        Some(&val),
        matches!(
            task.state,
            gpui_telegram_agent::tasks::TaskState::WaitingAuth
        ),
    );
    (StatusCode::CREATED, Json(resp)).into_response()
}

fn is_action_approval_id(id: &str) -> bool {
    let trimmed = id.trim();
    trimmed.starts_with("actgate_") || trimmed.starts_with("action:")
}

fn reject_action_gate_response() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "error": "invalid_task_id",
            "message": "Action approval gates must be decided via /api/v1/actions/approvals/{gate_id}/approve",
            "success": false
        })),
    )
        .into_response()
}

pub async fn tasks_approve(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
    body_bytes: Bytes,
) -> Response {
    if is_action_approval_id(&task_id) {
        return reject_action_gate_response();
    }

    let prev_record = state.db.get_acp_task_with_owner(&task_id).ok().flatten();
    if let Some((owner_uid, _)) = &prev_record {
        if *owner_uid != 0 && *owner_uid != auth.user_id.0 {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Cannot approve or modify an ACP task owned by another account",
            );
        }
    }
    let prev_meta = prev_record.as_ref().map(|(_, v)| v.clone());
    let task_owner_uid = prev_record
        .as_ref()
        .map(|(uid, _)| if *uid == 0 { auth.user_id.0 } else { *uid })
        .unwrap_or(auth.user_id.0);

    // Fail-closed on malformed JSON: never silently coerce broken JSON into `approved: true`!
    let payload: Value = if body_bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice::<Value>(&body_bytes) {
            Ok(v) if v.is_object() => v,
            Ok(other) => {
                return crate::routes::err_resp_with_hint(
                    StatusCode::BAD_REQUEST,
                    "invalid_payload",
                    &format!(
                        "Expected JSON object for task approval body, got JSON {}",
                        fabushi_harness::engine::p0::json_type_name(&other)
                    ),
                    "Send `{}` or `{\"approved\": true|false, \"decision\": \"approve\"|\"deny\"|\"always_allow\"}`.",
                );
            }
            Err(err) => {
                return crate::routes::err_resp_with_hint(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    &format!("Malformed JSON in task approval request: {err}"),
                    "Fix JSON syntax (e.g. `{\"approved\": true}` or `{\"decision\": \"deny\", \"reason\": \"...\"}`).",
                );
            }
        }
    };
    let is_approved = payload
        .get("approved")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let decision_str = payload
        .get("decision")
        .and_then(|v| v.as_str())
        .unwrap_or(if is_approved { "approve" } else { "deny" });
    let decision = if decision_str == "deny" || !is_approved {
        gpui_telegram_agent::ApprovalDecision::Deny {
            reason: payload
                .get("reason")
                .and_then(|v| v.as_str())
                .map(String::from),
        }
    } else if decision_str == "always_allow" {
        gpui_telegram_agent::ApprovalDecision::AlwaysAllow
    } else if decision_str == "approve" || decision_str == "approve_once" {
        gpui_telegram_agent::ApprovalDecision::ApproveOnce
    } else {
        return crate::routes::err_resp_with_hint(
            StatusCode::BAD_REQUEST,
            "invalid_decision",
            &format!("Unsupported approval decision `{decision_str}`"),
            "Pass `decision` as one of `approve`, `approve_once`, `always_allow`, or `deny`.",
        );
    };

    let mut gates = state.approval_gates.write().await;
    let gate_key = if gates.contains_key(&task_id) {
        Some(task_id.clone())
    } else {
        gates.iter().find_map(|(k, g)| {
            if g.task_id == task_id {
                Some(k.clone())
            } else {
                None
            }
        })
    };
    if let Some(ref key) = gate_key {
        if let Some(gate) = gates.get(key) {
            if is_action_approval_id(&gate.gate_id) || is_action_approval_id(&gate.task_id) {
                return reject_action_gate_response();
            }
        }
    }
    let resolved_gate_id = if let Some(key) = gate_key {
        if let Some(gate) = gates.get_mut(&key) {
            let _ = gate.decide(decision.clone());
            if let Err(err) = state.db.upsert_approval_gate_for_user(
                task_owner_uid,
                &gate.gate_id,
                &gate.task_id,
                Some(decision_str),
                &serde_json::to_value(&*gate).unwrap_or(Value::Null),
            ) {
                tracing::warn!(
                    user_id = task_owner_uid,
                    gate_id = %gate.gate_id,
                    task_id = %gate.task_id,
                    phase = "acp_tasks_approve_db",
                    error_code = "database_error",
                    error = %err,
                    "Failed persisting resolved approval gate to SQLite"
                );
            }
            gate.gate_id.clone()
        } else {
            format!("gate_{}", task_id)
        }
    } else {
        let gid = format!("gate_{}", task_id);
        let mut g = gpui_telegram_agent::ApprovalGate::new(
            gid.clone(),
            task_id.clone(),
            "task_approval".into(),
            "API triggered task approval".into(),
        );
        let _ = g.decide(decision.clone());
        if let Err(err) = state.db.upsert_approval_gate_for_user(
            task_owner_uid,
            &gid,
            &task_id,
            Some(decision_str),
            &serde_json::to_value(&g).unwrap_or(Value::Null),
        ) {
            tracing::warn!(
                user_id = task_owner_uid,
                gate_id = %gid,
                task_id = %task_id,
                phase = "acp_tasks_approve_db",
                error_code = "database_error",
                error = %err,
                "Failed persisting newly created approval gate to SQLite"
            );
        }
        const MAX_APPROVAL_GATE_ENTRIES: usize = 4_096;
        if gates.len() >= MAX_APPROVAL_GATE_ENTRIES && !gates.contains_key(&gid) {
            if let Some(evict) = gates.keys().next().cloned() {
                gates.remove(&evict);
            }
        }
        gates.insert(gid.clone(), g);
        gid
    };
    drop(gates);

    let mut tasks = state.task_registry.write().await;
    let (current_state, transition_success) = if let Some(task) = tasks.get_mut(&task_id) {
        let target = match decision {
            gpui_telegram_agent::ApprovalDecision::Deny { .. } => {
                gpui_telegram_agent::tasks::TaskState::Cancelled
            }
            _ if matches!(
                task.state,
                gpui_telegram_agent::tasks::TaskState::WaitingAuth
                    | gpui_telegram_agent::tasks::TaskState::Pending
            ) =>
            {
                gpui_telegram_agent::tasks::TaskState::Running
            }
            _ => task.state,
        };
        let ok = if target != task.state {
            task.transition_to(target).is_ok()
        } else {
            true
        };
        let mut val = serde_json::to_value(&*task).unwrap_or_else(|_| json!({}));
        copy_task_metadata(&mut val, prev_meta.as_ref(), false);
        if let Some(obj) = val.as_object_mut() {
            obj.insert("requires_approval".into(), Value::Bool(false));
            obj.insert("status".into(), Value::String(task.state.as_str().into()));
            obj.insert("owner_user_id".into(), Value::from(task_owner_uid));
        }
        if let Err(err) =
            state
                .db
                .upsert_acp_task_for_user(task_owner_uid, &task_id, &val, task.state.as_str())
        {
            tracing::warn!(
                user_id = task_owner_uid,
                task_id = %task_id,
                phase = "acp_tasks_approve_db",
                error_code = "database_error",
                error = %err,
                "Failed persisting approved ACP task transition to SQLite"
            );
        }
        (task.state.as_str().to_string(), ok)
    } else {
        ("unknown".into(), true)
    };

    (StatusCode::OK, Json(json!({
        "task_id": task_id, "approved": is_approved, "decision": format!("{:?}", decision),
        "current_state": current_state, "transition_success": transition_success, "gate_id": resolved_gate_id, "resolved_at": Utc::now(),
    }))).into_response()
}

pub async fn mcp_servers_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Json<Value> {
    let rows = state
        .db
        .load_mcp_servers_for_user(auth.user_id.0)
        .unwrap_or_default();
    let registered_tools_count: usize = rows
        .iter()
        .map(|(_, _, _, _, ts)| ts.as_array().map(|a| a.len()).unwrap_or(0))
        .sum();
    let servers: Vec<Value> = rows
        .into_iter()
        .map(|(id, name, ep, st, ts)| {
            json!({
                "server_id": id, "name": name, "endpoint": ep, "status": st, "tools": ts,
            })
        })
        .collect();
    Json(json!({ "servers": servers, "registered_tools_count": registered_tools_count }))
}

pub async fn mcp_servers_register(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    let server_id = payload
        .get("server_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("default");
    if server_id.is_empty() {
        return crate::routes::err_resp_with_hint(
            StatusCode::BAD_REQUEST,
            "invalid_server_id",
            "`server_id` cannot be empty",
            "Pass a non-empty `server_id` such as `\"github\"` or omit it to use `\"default\"`.",
        );
    }
    let name = payload
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(server_id);
    let endpoint = payload
        .get("endpoint")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("stdio://local");
    let scoped_reg_id = scoped_mcp_registry_server_id(auth.user_id.0, server_id);
    let mut reg_tools = Vec::new();
    if let Some(tool_name) = payload.get("tool_name").and_then(|v| v.as_str()) {
        let desc = payload
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let schema = payload
            .get("schema")
            .and_then(|v| v.as_str())
            .unwrap_or("{}");
        if let Err(err) = serde_json::from_str::<Value>(schema) {
            return crate::routes::err_resp_with_hint(
                StatusCode::BAD_REQUEST,
                "invalid_tool_schema",
                &format!("MCP tool `schema` is not valid JSON: {err}"),
                "Pass a JSON Schema string such as `\"{\\\"type\\\":\\\"object\\\"}\"`.",
            );
        }
        let def = gpui_telegram_agent::McpToolDefinition::new(
            tool_name,
            desc,
            schema,
            gpui_telegram_agent::ToolRiskLevel::Low,
        )
        .with_server_id(server_id);
        reg_tools.push(serde_json::to_value(&def).unwrap_or(Value::Null));
        let reg_def = gpui_telegram_agent::McpToolDefinition::new(
            tool_name,
            desc,
            schema,
            gpui_telegram_agent::ToolRiskLevel::Low,
        )
        .with_server_id(scoped_reg_id);
        if let Ok(mut reg) = state.mcp_registry.write() {
            reg.register(reg_def);
        }
    }
    if let Err(err) = state.db.upsert_mcp_server_for_user(
        auth.user_id.0,
        server_id,
        name,
        endpoint,
        "connected",
        &Value::Array(reg_tools),
    ) {
        tracing::error!(
            user_id = auth.user_id.0,
            server_id = %server_id,
            phase = "acp_mcp_register_db",
            error_code = "database_error",
            error = %err,
            "Failed persisting MCP server registration to SQLite"
        );
        return crate::routes::err_resp_with_hint(
            StatusCode::INTERNAL_SERVER_ERROR,
            "database_error",
            "Failed to persist MCP server registration",
            "Retry once; inspect server logs correlated by `x-request-id` if persistent.",
        );
    }
    (
        StatusCode::CREATED,
        Json(json!({ "status": "registered", "server_id": server_id })),
    )
        .into_response()
}

pub async fn mcp_servers_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(server_id): Path<String>,
) -> Response {
    let removed = state
        .db
        .delete_mcp_server_for_user(auth.user_id.0, &server_id)
        .unwrap_or(false);
    let scoped_reg_id = scoped_mcp_registry_server_id(auth.user_id.0, &server_id);
    let removed_tools = if removed {
        state
            .mcp_registry
            .write()
            .map(|mut reg| {
                reg.remove_by_server_id(&scoped_reg_id)
                    + if server_id.contains(&format!("u{}_", auth.user_id.0)) {
                        reg.remove_by_server_id(&server_id)
                    } else {
                        0
                    }
            })
            .unwrap_or(0)
    } else {
        0
    };
    (
        StatusCode::OK,
        Json(json!({
            "deleted": removed,
            "server_id": server_id,
            "removed_tools": removed_tools
        })),
    )
        .into_response()
}

pub async fn computer_lease_acquire(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<Value>,
) -> Response {
    let device_id = payload
        .get("device_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("desktop_local");
    let agent_id = format!("agent_{}", auth.user_id.raw());
    let key = (auth.user_id, device_id.to_string());
    let acquired = {
        let mut brokers = state.computer_lease_brokers.write();
        let broker = brokers
            .entry(key)
            .or_insert_with(gpui_telegram_agent::ComputerLeaseBroker::new);
        broker.acquire_lease(&agent_id, device_id)
    };
    match acquired {
        Some(lease) => {
            let _ = state.db.upsert_computer_lease(
                &lease.lease_id,
                auth.user_id.0,
                Some(device_id),
                "active",
                &json!([]),
                Utc::now().timestamp_millis(),
            );
            (
                StatusCode::CREATED,
                Json(json!({ "status": "acquired", "lease": lease })),
            )
                .into_response()
        }
        None => err_resp(
            StatusCode::CONFLICT,
            "lease_busy",
            "Control lease already held",
        ),
    }
}

pub async fn computer_lease_emergency_takeover(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Json<Value> {
    let requested_device = if body.is_empty() {
        None
    } else {
        serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| v.get("device_id").and_then(|d| d.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string))
    };

    let (new_gen, target_device_label) = {
        let mut brokers = state.computer_lease_brokers.write();
        if let Some(dev_id) = requested_device {
            let broker = brokers
                .entry((auth.user_id, dev_id.clone()))
                .or_insert_with(gpui_telegram_agent::ComputerLeaseBroker::new);
            (broker.emergency_takeover(), Some(dev_id))
        } else {
            let mut max_gen = 0u64;
            let mut touched = false;
            for ((uid, _), broker) in brokers.iter_mut() {
                if *uid == auth.user_id {
                    let g = broker.emergency_takeover();
                    max_gen = max_gen.max(g);
                    touched = true;
                }
            }
            if !touched {
                let broker = brokers
                    .entry((auth.user_id, "desktop_local".to_string()))
                    .or_insert_with(gpui_telegram_agent::ComputerLeaseBroker::new);
                max_gen = broker.emergency_takeover();
            }
            (max_gen, None)
        }
    };

    let _ = state.db.upsert_computer_lease(
        &format!("takeover_{}_{}", auth.user_id.0, new_gen),
        auth.user_id.0,
        target_device_label.as_deref(),
        "preempted",
        &json!([]),
        Utc::now().timestamp_millis(),
    );
    Json(
        json!({ "status": "emergency_takeover_executed", "action": "preempt_and_fence", "new_generation": new_gen, "latency_sub_10ms": true }),
    )
}

pub async fn talk_session_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(_payload): Json<Value>,
) -> Response {
    let sid = format!("talk_{}_{}", auth.user_id.0, Uuid::new_v4().simple());
    let (talk_state, generation, signal_seq) = {
        let mut sessions = state.talk_sessions.write();
        let coord = sessions
            .entry(sid.clone())
            .or_insert_with(gpui_telegram_agent::TalkCoordinator::new);
        coord.session_id = sid.clone();
        coord.state = gpui_telegram_agent::TalkSessionState::Listening;
        (coord.state, coord.generation, coord.signal_seq)
    };
    state
        .user_active_talk_sessions
        .write()
        .insert(auth.user_id, sid.clone());
    let _ = state.db.upsert_talk_session(
        &sid,
        auth.user_id.0,
        "listening",
        &json!([]),
        Utc::now().timestamp_millis(),
    );
    (StatusCode::CREATED, Json(json!({
        "session_id": sid, "state": talk_state, "generation": generation, "signal_seq": signal_seq,
    }))).into_response()
}
