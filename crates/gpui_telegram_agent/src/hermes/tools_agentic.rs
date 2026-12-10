use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::task::JoinSet;

use crate::acp::{SubagentLifecycleStatus, SubagentLineage};
use crate::computer::cua_executor::{
    SandboxToolRequest, TargetedCuaRequest, format_cua_refusal_for_llm,
};
use crate::computer::{
    AgentCloudServerConfigInput, AgentComputerExecInput, AgentComputerExecOutput,
    CUA_BACKEND_UNAVAILABLE_ERR, ComputerCloudProvider, CuaAction, CuaExecutor,
    redact_cloud_secrets,
};
use crate::mcp::{ToolPermissionDock, ToolPermissionRequest, ToolRiskLevel};
use crate::talk::TalkSessionState;
use crate::tasks::{CronExecutionRecord, CronRoutine};
use fabushi_harness::computer_use::{
    ComputerUsePermissionMode, ComputerUsePolicyGate, CuaDriverSidecarConfig,
    LiveComputerUseCoordinator, SandboxRuntimeKind, SidecarAvailability, TeleportCandidateInput,
    TeleportManifestProposalRequest,
};
use fabushi_harness::sanitize_tool_arguments;
use fabushi_harness::security::approval::ApprovalLedger;
use gpui_telegram_proto::computer_contracts::{
    ActionTarget, AgentCursorPresenceDto, InputDeliveryMode, StatePredicateDto, TakeoverController,
    TeleportItemKind, TrajectoryStepDto, WindowCaptureMode,
};
use gpui_telegram_proto::remote_control_contracts::{StreamTargetKind, WindowStreamMode};

use mahayana_host_runtime::agents::agent_messaging::{
    SAND_CREATE_AGENT_TOOL_NAME, SAND_SEND_TO_AGENT_TOOL_NAME, SAND_UPDATE_AGENT_TOOL_NAME,
};

use super::security::{
    ApprovalMode, AutoReviewVerdict, compute_content_sha256, scan_content_for_injection,
};
use super::toolsets::{
    HermesInlineButton, HermesToolContext, HermesToolResult, HermesUiAction,
    SubagentDelegationOutcome, SubagentDelegationRequest, ToolsetId,
};

pub const LOCAL_MEMORY_LIMIT_CHARS: usize = 2200;
pub const LOCAL_USER_LIMIT_CHARS: usize = 1375;
pub const MEMORY_ENTRY_DELIMITER: &str = "\n§\n";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanChecklistItem {
    pub text: String,
    pub checked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanChecklist {
    pub id: String,
    pub title: String,
    pub items: Vec<KanbanChecklistItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanCard {
    pub id: String,
    pub board_id: String,
    pub column: String,
    pub position: usize,
    pub title: String,
    pub description: String,
    pub priority: String,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    pub comments: Vec<KanbanComment>,
    pub checklists: Vec<KanbanChecklist>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanBoard {
    pub id: String,
    pub name: String,
    pub description: String,
    pub columns: Vec<String>,
    pub created_at: DateTime<Utc>,
}

fn default_cron_execution_mode() -> String {
    "ai_prompt".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalCronJob {
    pub routine: CronRoutine,
    pub prompt: String,
    pub target_chat_id: Option<i64>,
    pub model: Option<String>,
    /// Execution mode: `"ai_prompt"` (default), `"zero_token_script"`, or `"zero_token_workflow"`.
    #[serde(default = "default_cron_execution_mode")]
    pub execution_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_program: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub script_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_json: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationConnection {
    pub name: String,
    pub provider: String,
    pub endpoint: Option<String>,
    pub masked_secret: Option<String>,
    pub connected: bool,
    pub updated_at: DateTime<Utc>,
    pub last_tested_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSkillEntry {
    pub name: String,
    pub description: String,
    pub content: String,
    pub tags: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopPanelState {
    pub active_destination: String,
    pub open_panels: Vec<String>,
    pub last_action: Option<String>,
}

impl Default for DesktopPanelState {
    fn default() -> Self {
        Self {
            active_destination: "chats".into(),
            open_panels: vec!["chat_stage".into()],
            last_action: None,
        }
    }
}

/// Self-contained stateful agentic store used standalone or alongside `HermesStateBridge`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct LocalAgenticStore {
    pub boards: HashMap<String, KanbanBoard>,
    pub cards: HashMap<String, KanbanCard>,
    pub cron_jobs: HashMap<String, LocalCronJob>,
    pub connections: HashMap<String, IntegrationConnection>,
    pub memory_entries: Vec<String>,
    pub user_entries: Vec<String>,
    pub skills: HashMap<String, LocalSkillEntry>,
    pub honcho_observations: HashMap<String, Vec<(String, String, DateTime<Utc>)>>,
    pub session_notes: Vec<(String, String, DateTime<Utc>)>,
    pub lineage: SubagentLineage,
    pub desktop_state: DesktopPanelState,
    pub ui_action_log: Vec<HermesUiAction>,
}

impl LocalAgenticStore {
    pub fn new() -> Self {
        Self::default()
    }
}

pub async fn execute_agentic_tool(
    name: &str,
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    match name {
        "delegate_task" => tool_delegate_task(args, ctx).await,
        "workflow_manage" => super::workflow_tools::tool_workflow_manage(args, ctx).await,
        "distill_automation_workflow" => {
            super::workflow_tools::tool_distill_automation_workflow(args, ctx).await
        }
        "cronjob_manage" => tool_cronjob_manage(args, ctx).await,
        "kanban_list_boards"
        | "kanban_create_board"
        | "kanban_get_board"
        | "kanban_create_card"
        | "kanban_get_card"
        | "kanban_update_card"
        | "kanban_move_card"
        | "kanban_delete_card"
        | "kanban_assign_card"
        | "kanban_add_comment"
        | "kanban_list_comments"
        | "kanban_add_checklist"
        | "kanban_toggle_checklist"
        | "kanban_search_cards" => tool_kanban(name, args, ctx).await,
        "clarify" => tool_clarify(args, ctx).await,
        "desktop_ui_inspect" => tool_desktop_ui_inspect(ctx).await,
        "desktop_ui_act" => tool_desktop_ui_act(args, ctx).await,
        "computer_use" => tool_computer_use(args, ctx).await,
        "computer_list" => tool_computer_list(ctx).await,
        "computer_bind" => tool_computer_bind(args, ctx).await,
        "computer_configure_cloud" => tool_computer_configure_cloud(args, ctx).await,
        "computer_exec" => tool_computer_exec(args, ctx).await,
        "computer_file" => tool_computer_file(args, ctx).await,
        "computer_screen" => tool_computer_screen(args, ctx).await,
        "computer_capabilities" => tool_computer_capabilities(args, ctx).await,
        "computer_windows" => tool_computer_windows(args, ctx).await,
        "computer_window_state" => tool_computer_window_state(args, ctx).await,
        "computer_verify_state" => tool_computer_verify_state(args, ctx).await,
        "computer_sandbox" => tool_computer_sandbox(args, ctx).await,
        "computer_teleport_prepare" => tool_computer_teleport_prepare(args, ctx).await,
        "computer_trajectory" => tool_computer_trajectory(args, ctx).await,
        "voice_session" => tool_voice_session(args, ctx),
        "manage_connections" => tool_manage_connections(args, ctx).await,
        "think" | "reason" => tool_reasoning(name, args),
        "mcp_list_tools" => tool_mcp_list_tools(ctx),
        "mcp_call" => tool_mcp_call(args, ctx).await,
        "session_search" => tool_session_search(args, ctx).await,
        "memory" => tool_memory(args, ctx).await,
        "skill_manage" => tool_skill_manage(args, ctx).await,
        "honcho_profile" => tool_honcho_profile(args, ctx).await,
        "group_workspace_list" => tool_group_workspace_list(args, ctx).await,
        "group_workspace_read" => tool_group_workspace_read(args, ctx).await,
        "group_workspace_write" => tool_group_workspace_write(args, ctx).await,
        name if name == SAND_SEND_TO_AGENT_TOOL_NAME => tool_fabushi_send_to_agent(args, ctx),
        name if name == SAND_CREATE_AGENT_TOOL_NAME => tool_fabushi_create_agent(args, ctx),
        name if name == SAND_UPDATE_AGENT_TOOL_NAME => tool_fabushi_update_agent(args, ctx),
        _ => HermesToolResult::err(name, format!("Unknown agentic tool '{name}'")),
    }
}

fn tool_fabushi_send_to_agent(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(handler) = ctx.teammate_handler.as_ref() else {
        return HermesToolResult::err(
            SAND_SEND_TO_AGENT_TOOL_NAME,
            "Fabushi teammate runtime handler is not attached",
        );
    };
    let target_id = args
        .get("targetId")
        .or_else(|| args.get("target_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let message = args
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if target_id.is_empty() || message.is_empty() {
        return HermesToolResult::err(
            SAND_SEND_TO_AGENT_TOOL_NAME,
            "SendToAgent requires non-empty targetId and message",
        );
    }
    let priority = args
        .get("priority")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let from_agent_id = ctx
        .bound_agent_id
        .as_deref()
        .map(str::to_string)
        .or_else(|| ctx.bot_id.map(|id| format!("bot-{id}")))
        .unwrap_or_else(|| "main".to_string());

    match handler.send_to_agent(
        &from_agent_id,
        ctx.chat_id,
        target_id,
        message,
        priority,
        ctx.caller_depth,
    ) {
        Ok(payload) => HermesToolResult::ok(
            SAND_SEND_TO_AGENT_TOOL_NAME,
            serde_json::to_string_pretty(&payload).unwrap_or_default(),
            Some(payload),
        ),
        Err(err) => HermesToolResult::err(SAND_SEND_TO_AGENT_TOOL_NAME, err),
    }
}

fn tool_fabushi_create_agent(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(handler) = ctx.teammate_handler.as_ref() else {
        return HermesToolResult::err(
            SAND_CREATE_AGENT_TOOL_NAME,
            "Fabushi teammate runtime handler is not attached",
        );
    };
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let description = args
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if name.is_empty() {
        return HermesToolResult::err(
            SAND_CREATE_AGENT_TOOL_NAME,
            "CreateAgent requires a non-empty name",
        );
    }
    let avatar_shape = args
        .get("avatarShape")
        .or_else(|| args.get("avatar_shape"))
        .and_then(Value::as_str);
    let avatar_color = args
        .get("avatarColor")
        .or_else(|| args.get("avatar_color"))
        .and_then(Value::as_str);
    let creator_id = ctx
        .bound_agent_id
        .as_deref()
        .map(str::to_string)
        .or_else(|| ctx.bot_id.map(|id| format!("bot-{id}")))
        .unwrap_or_else(|| "main".to_string());

    match handler.create_agent(
        &creator_id,
        ctx.chat_id,
        name,
        description,
        avatar_shape,
        avatar_color,
    ) {
        Ok(payload) => HermesToolResult::ok(
            SAND_CREATE_AGENT_TOOL_NAME,
            serde_json::to_string_pretty(&payload).unwrap_or_default(),
            Some(payload),
        ),
        Err(err) => HermesToolResult::err(SAND_CREATE_AGENT_TOOL_NAME, err),
    }
}

fn tool_fabushi_update_agent(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(handler) = ctx.teammate_handler.as_ref() else {
        return HermesToolResult::err(
            SAND_UPDATE_AGENT_TOOL_NAME,
            "Fabushi teammate runtime handler is not attached",
        );
    };
    let caller_id = ctx
        .bound_agent_id
        .as_deref()
        .map(str::to_string)
        .or_else(|| ctx.bot_id.map(|id| format!("bot-{id}")))
        .unwrap_or_else(|| "main".to_string());
    let target_id = args
        .get("targetId")
        .or_else(|| args.get("target_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&caller_id);

    let name = args.get("name").and_then(Value::as_str);
    let description = args.get("description").and_then(Value::as_str);
    let avatar_shape = args
        .get("avatarShape")
        .or_else(|| args.get("avatar_shape"))
        .and_then(Value::as_str);
    let avatar_color = args
        .get("avatarColor")
        .or_else(|| args.get("avatar_color"))
        .and_then(Value::as_str);

    match handler.update_agent(
        &caller_id,
        target_id,
        name,
        description,
        avatar_shape,
        avatar_color,
    ) {
        Ok(payload) => HermesToolResult::ok(
            SAND_UPDATE_AGENT_TOOL_NAME,
            serde_json::to_string_pretty(&payload).unwrap_or_default(),
            Some(payload),
        ),
        Err(err) => HermesToolResult::err(SAND_UPDATE_AGENT_TOOL_NAME, err),
    }
}

// ----------------------------------------------------------------------------
// 1. Subagent Delegation (`delegate_task`)
// ----------------------------------------------------------------------------

async fn tool_delegate_task(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    // Strictly monotonic depth ceiling: a child can narrow max_depth, never widen past ctx.max_depth.
    let parent_depth_cap = ctx
        .toolsets
        .read()
        .ok()
        .and_then(|r| r.locked_policy().and_then(|p| p.max_delegation_depth))
        .map(|d| ctx.max_depth.min(d))
        .unwrap_or(ctx.max_depth)
        .min(8);
    let max_depth = args
        .get("max_depth")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(parent_depth_cap)
        .min(parent_depth_cap);

    if ctx.caller_depth >= max_depth {
        return HermesToolResult::err(
            "delegate_task",
            format!(
                "Subagent delegation depth limit reached (depth={} >= max_depth={max_depth})",
                ctx.caller_depth
            ),
        );
    }

    let parent_allowed_toolsets = ctx
        .toolsets
        .read()
        .map(|r| r.effective_allowed_toolsets())
        .unwrap_or_default();

    let narrow_toolsets = |requested: Vec<ToolsetId>| -> Result<Vec<ToolsetId>, String> {
        if requested.is_empty() {
            let mut narrowed: Vec<ToolsetId> = super::toolsets::ToolsetPreset::Safe
                .toolsets()
                .into_iter()
                .filter(|ts| parent_allowed_toolsets.contains(ts))
                .collect();
            if narrowed.is_empty() {
                narrowed = parent_allowed_toolsets.iter().copied().collect();
            }
            return Ok(narrowed);
        }
        let narrowed: Vec<ToolsetId> = requested
            .iter()
            .copied()
            .filter(|ts| parent_allowed_toolsets.contains(ts))
            .collect();
        if narrowed.is_empty() {
            let denied: Vec<&str> = requested.iter().map(ToolsetId::as_str).collect();
            return Err(format!(
                "Delegated subagent requested toolset(s) [{}] outside parent's allowed policy",
                denied.join(", ")
            ));
        }
        Ok(narrowed)
    };

    let max_concurrent = args
        .get("max_concurrent")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(ctx.max_concurrent_subagents)
        .clamp(1, 16);
    let default_timeout_secs = args
        .get("timeout_secs")
        .and_then(|v| v.as_u64())
        .map(|v| v.clamp(1, 600));

    if ctx.is_cancelled() {
        return HermesToolResult::err("delegate_task", "Parent turn was cancelled");
    }

    let mut requests: Vec<SubagentDelegationRequest> = Vec::new();
    if let Some(tasks) = args.get("tasks").and_then(|v| v.as_array()) {
        for (idx, t) in tasks.iter().enumerate() {
            let prompt = t
                .get("prompt")
                .or_else(|| t.get("task"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if prompt.is_empty() {
                continue;
            }
            let id = t
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("sub_{}_{}", idx + 1, uuid::Uuid::new_v4().simple()));
            let role = t
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or("worker")
                .to_string();
            let raw_toolsets = parse_toolset_list(t.get("toolsets"));
            let toolsets = match narrow_toolsets(raw_toolsets) {
                Ok(ts) => ts,
                Err(err) => return HermesToolResult::err("delegate_task", err),
            };
            let model = t
                .get("model")
                .or_else(|| args.get("model"))
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            let task_timeout_secs = t
                .get("timeout_secs")
                .and_then(|v| v.as_u64())
                .map(|v| v.clamp(1, 600))
                .or(default_timeout_secs);
            requests.push(SubagentDelegationRequest {
                task_id: id,
                parent_session_id: ctx.session_id.clone(),
                role,
                prompt,
                toolsets,
                model,
                depth: ctx.caller_depth + 1,
                max_depth,
                timeout_secs: task_timeout_secs,
            });
        }
    } else if let Some(prompt) = args
        .get("task")
        .or_else(|| args.get("prompt"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let role = args
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("specialist")
            .to_string();
        let raw_toolsets = parse_toolset_list(args.get("toolsets"));
        let toolsets = match narrow_toolsets(raw_toolsets) {
            Ok(ts) => ts,
            Err(err) => return HermesToolResult::err("delegate_task", err),
        };
        let model = args
            .get("model")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        requests.push(SubagentDelegationRequest {
            task_id: format!("sub_{}", uuid::Uuid::new_v4().simple()),
            parent_session_id: ctx.session_id.clone(),
            role,
            prompt: prompt.to_string(),
            toolsets,
            model,
            depth: ctx.caller_depth + 1,
            max_depth,
            timeout_secs: default_timeout_secs,
        });
    }

    if requests.is_empty() {
        return HermesToolResult::err(
            "delegate_task",
            "Provide 'task'/'prompt' or non-empty 'tasks' array",
        );
    }

    if let Ok(mut store) = ctx.agentic_store.lock() {
        for req in &requests {
            store.lineage.add_agent(
                req.task_id.clone(),
                Some(ctx.session_id.clone()),
                req.role.clone(),
            );
        }
    }
    if let Some(bridge) = &ctx.state_bridge {
        for req in &requests {
            let _ = bridge
                .record_lineage(&req.task_id, Some(&ctx.session_id), &req.role, "running")
                .await;
        }
    }

    let mut all_outcomes: Vec<SubagentDelegationOutcome> = Vec::with_capacity(requests.len());
    for batch in requests.chunks(max_concurrent) {
        if ctx.is_cancelled() {
            for req in batch {
                all_outcomes.push(SubagentDelegationOutcome {
                    task_id: req.task_id.clone(),
                    role: req.role.clone(),
                    success: false,
                    summary: "Cancelled: parent turn was cancelled".into(),
                    tool_calls_used: 0,
                    duration_ms: 0,
                });
            }
            continue;
        }
        let mut join_set = JoinSet::new();
        for req in batch.iter().cloned() {
            let mut child_ctx = ctx.child_for_subagent(
                format!("{}:{}", ctx.session_id, req.task_id),
                if req.toolsets.is_empty() {
                    None
                } else {
                    Some(&req.toolsets)
                },
            );
            child_ctx.max_depth = max_depth;
            join_set.spawn(async move { run_single_subagent(req, child_ctx).await });
        }
        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok(outcome) => all_outcomes.push(outcome),
                Err(e) => all_outcomes.push(SubagentDelegationOutcome {
                    task_id: "unknown".into(),
                    role: "worker".into(),
                    success: false,
                    summary: format!("Subagent task panicked/aborted: {e}"),
                    tool_calls_used: 0,
                    duration_ms: 0,
                }),
            }
            if ctx.is_cancelled() {
                join_set.abort_all();
            }
        }
    }

    if let Ok(mut store) = ctx.agentic_store.lock() {
        for outcome in &all_outcomes {
            store.lineage.mark_completed(
                &outcome.task_id,
                if outcome.success {
                    SubagentLifecycleStatus::Done
                } else {
                    SubagentLifecycleStatus::Error
                },
            );
        }
    }
    if let Some(bridge) = &ctx.state_bridge {
        for outcome in &all_outcomes {
            let st = if outcome.success { "done" } else { "error" };
            let _ = bridge
                .record_lineage(&outcome.task_id, Some(&ctx.session_id), &outcome.role, st)
                .await;
        }
    }

    let all_ok = all_outcomes.iter().all(|o| o.success);
    let synthesized = all_outcomes
        .iter()
        .map(|o| format!("[{} ({})]: {}", o.role, o.task_id, o.summary))
        .collect::<Vec<_>>()
        .join("\n");

    let mut res = HermesToolResult::ok(
        "delegate_task",
        format!(
            "Completed {} subagent task(s) (depth={}/{}):\n{}",
            all_outcomes.len(),
            ctx.caller_depth + 1,
            max_depth,
            synthesized
        ),
        Some(
            json!({"count": all_outcomes.len(), "depth": ctx.caller_depth + 1, "max_depth": max_depth, "max_concurrent": max_concurrent, "outcomes": all_outcomes, }),
        ),
    );
    if !all_ok {
        res.success = false;
        res.error = Some("One or more delegated subagents failed".into());
    }
    res
}

async fn run_single_subagent(
    req: SubagentDelegationRequest,
    child_ctx: HermesToolContext,
) -> SubagentDelegationOutcome {
    let start = std::time::Instant::now();
    if child_ctx.is_cancelled() {
        return SubagentDelegationOutcome {
            task_id: req.task_id,
            role: req.role,
            success: false,
            summary: "Cancelled: parent turn was cancelled".into(),
            tool_calls_used: 0,
            duration_ms: start.elapsed().as_millis() as u64,
        };
    }
    if let Some(bridge) = &child_ctx.state_bridge {
        match bridge.delegate_subagent(req.clone()).await {
            Ok(outcome) => return outcome,
            Err(e) => {
                return SubagentDelegationOutcome {
                    task_id: req.task_id,
                    role: req.role,
                    success: false,
                    summary: e,
                    tool_calls_used: 0,
                    duration_ms: start.elapsed().as_millis() as u64,
                };
            }
        }
    }

    // Without an attached `HermesStateBridge`, subagent execution cannot run an isolated
    // child turn; fail honestly rather than returning a fabricated `success: true` placeholder.
    SubagentDelegationOutcome {
        task_id: req.task_id,
        role: req.role,
        success: false,
        summary: "Subagent delegation unavailable: no HermesStateBridge is attached to execute isolated child turns".into(),
        tool_calls_used: 0,
        duration_ms: start.elapsed().as_millis() as u64,
    }
}

fn parse_toolset_list(val: Option<&Value>) -> Vec<ToolsetId> {
    val.and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().and_then(ToolsetId::from_str))
                .collect()
        })
        .unwrap_or_default()
}

// ----------------------------------------------------------------------------
// 2. Cronjob Management (`cronjob_manage`)
// ----------------------------------------------------------------------------

async fn tool_cronjob_manage(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    // 1. Always intercept zero-token script/browser/workflow creations and any operation targeting
    //    a workflow-owned ID BEFORE `state_bridge` so both Desktop and Server route directly into
    //    `fabushi_harness::FabushiWorkflowService` with real execution (never silent field drops
    //    or fake "Triggered cron job" stubs!).
    if let Some(res) = super::workflow_tools::try_handle_cron_via_workflow_service(&args, ctx).await
    {
        return res;
    }

    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list")
        .to_ascii_lowercase();

    if let Some(bridge) = &ctx.state_bridge {
        return match bridge.cron_op(&args).await {
            Ok(mut val) => {
                if action == "list" {
                    let wf_jobs = super::workflow_tools::list_workflow_jobs_for_cron_merge(ctx);
                    if !wf_jobs.is_empty() {
                        if let Some(arr) = val.get_mut("jobs").and_then(Value::as_array_mut) {
                            let existing_ids: std::collections::HashSet<String> = arr
                                .iter()
                                .filter_map(|j| {
                                    j.get("id")
                                        .or_else(|| j.get("job_id"))
                                        .and_then(Value::as_str)
                                        .map(ToString::to_string)
                                })
                                .collect();
                            for wj in wf_jobs {
                                let wid = wj
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string();
                                if !existing_ids.contains(&wid) {
                                    arr.push(wj);
                                }
                            }
                        }
                    }
                }
                HermesToolResult::ok(
                    "cronjob_manage",
                    serde_json::to_string_pretty(&val).unwrap_or_default(),
                    Some(val),
                )
            }
            Err(e) => HermesToolResult::err("cronjob_manage", e),
        };
    }

    if action == "run_now" {
        let Some(id) = args.get("id").and_then(|v| v.as_str()) else {
            return HermesToolResult::err("cronjob_manage", "Missing required 'id'");
        };
        let job_snapshot = {
            let Ok(store) = ctx.agentic_store.lock() else {
                return HermesToolResult::err("cronjob_manage", "LocalAgenticStore lock poisoned");
            };
            let Some(snapshot) = store.cron_jobs.get(id).cloned() else {
                return HermesToolResult::err(
                    "cronjob_manage",
                    format!("Cron job '{id}' not found"),
                );
            };
            snapshot
        };
        let started_at = Utc::now();
        let is_zero_token = matches!(
            job_snapshot.execution_mode.as_str(),
            "zero_token_script" | "zero_token_workflow"
        );
        if !is_zero_token {
            return HermesToolResult::err(
                "cronjob_manage",
                format!(
                    "Cannot execute ai_prompt cron job '{id}' without an attached HermesEngine runtime (refusing fake trigger stub)"
                ),
            );
        }
        let (status_str, summary_str) = {
            let wf_res: Result<fabushi_harness::DurableWorkflow, String> =
                if let Some(wf_val) = job_snapshot.workflow_json.clone() {
                    serde_json::from_value(wf_val)
                        .map_err(|e| format!("invalid workflow_json: {e}"))
                } else if let Some(prog) = job_snapshot.script_program.clone() {
                    Ok(fabushi_harness::DurableWorkflow::single_script(
                        job_snapshot.routine.routine_id.clone(),
                        job_snapshot.routine.name.clone(),
                        "schedule",
                        prog,
                        job_snapshot.script_args.clone(),
                        job_snapshot.script_cwd.clone(),
                        std::collections::BTreeMap::new(),
                        Some(60),
                    ))
                } else {
                    Err("zero-token cronjob missing script_program or workflow_json".to_string())
                };
            match wf_res {
                Ok(wf) => {
                    let db_path = ctx.workspace_root.join(".fabushi_workflows_state.db");
                    match fabushi_harness::FabushiStateDb::open(&db_path) {
                        Ok(db) => {
                            let engine = fabushi_harness::DurableWorkflowEngine::new(Arc::new(db));
                            match engine
                                .run(
                                    &wf,
                                    json!({
                                        "cron_job_id": id,
                                        "cron_job_name": job_snapshot.routine.name,
                                    }),
                                    fabushi_harness::ExecutionSurface::Desktop,
                                )
                                .await
                            {
                                Ok(report) => {
                                    let ok = report.status
                                        != fabushi_harness::WorkflowRunStatus::Failed;
                                    let summary = format!(
                                        "Zero-token run ({:?}, llm_tokens_used={}): {}",
                                        report.status,
                                        report.llm_tokens_used,
                                        report.error.unwrap_or_else(|| {
                                            serde_json::to_string(&report.step_outputs)
                                                .unwrap_or_default()
                                        })
                                    );
                                    (
                                        if ok { "completed" } else { "failed" }.to_string(),
                                        summary,
                                    )
                                }
                                Err(e) => (
                                    "failed".to_string(),
                                    format!("Zero-token engine error: {e}"),
                                ),
                            }
                        }
                        Err(e) => (
                            "failed".to_string(),
                            format!("Failed to open workflow DB: {e}"),
                        ),
                    }
                }
                Err(e) => ("failed".to_string(), e),
            }
        };
        let finished_at = Utc::now();
        let rec = CronExecutionRecord {
            run_id: format!("run_{}", uuid::Uuid::new_v4().simple()),
            started_at,
            finished_at: Some(finished_at),
            status: status_str.clone(),
            output_summary: Some(summary_str.clone()),
        };
        if let Ok(mut store_reacquired) = ctx.agentic_store.lock() {
            if let Some(job_mut) = store_reacquired.cron_jobs.get_mut(id) {
                job_mut.routine.record_execution(rec.clone());
                job_mut.routine.compute_next_run(finished_at);
            }
        }
        let msg = format!(
            "Executed zero-token cron job '{id}' now (run_id={}, status={}, llm_tokens_used=0)",
            rec.run_id, rec.status
        );
        if status_str == "failed" {
            let mut res = HermesToolResult::err("cronjob_manage", summary_str);
            res.structured = Some(serde_json::to_value(&rec).unwrap_or_default());
            return res;
        }
        return HermesToolResult::ok(
            "cronjob_manage",
            msg,
            Some(serde_json::to_value(&rec).unwrap_or_default()),
        );
    }

    let Ok(mut store) = ctx.agentic_store.lock() else {
        return HermesToolResult::err("cronjob_manage", "LocalAgenticStore lock poisoned");
    };

    match action.as_str() {
        "create" => {
            let name = args
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("Unnamed Cron Job")
                .to_string();
            let schedule = args
                .get("schedule")
                .and_then(|v| v.as_str())
                .unwrap_or("@every 1h")
                .to_string();
            let prompt = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let timezone = args
                .get("timezone")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            let id = format!("cron_{}", uuid::Uuid::new_v4().simple());
            let mut routine = CronRoutine::new(id.clone(), schedule.clone())
                .with_name(name.clone())
                .with_time_zone(timezone);
            if !routine.validate_expression() {
                return HermesToolResult::err(
                    "cronjob_manage",
                    format!("Invalid cron or @every schedule expression: '{schedule}'"),
                );
            }
            let next_run = routine.compute_next_run(Utc::now());
            let script_program = args
                .get("script_program")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let script_args: Vec<String> = args
                .get("script_args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let script_cwd = args
                .get("script_cwd")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let workflow_json = args.get("workflow_json").filter(|v| !v.is_null()).cloned();
            if let Some(ref wf_val) = workflow_json {
                if let Err(e) = serde_json::from_value::<fabushi_harness::DurableWorkflow>(wf_val.clone()) {
                    return HermesToolResult::err(
                        "cronjob_manage",
                        format!("Invalid DurableWorkflow in 'workflow_json': {e}"),
                    );
                }
            }
            let execution_mode = args
                .get("execution_mode")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if workflow_json.is_some() {
                        "zero_token_workflow".to_string()
                    } else if script_program.is_some() {
                        "zero_token_script".to_string()
                    } else {
                        "ai_prompt".to_string()
                    }
                });
            let job = LocalCronJob {
                routine,
                prompt,
                target_chat_id: args
                    .get("target_chat_id")
                    .and_then(|v| v.as_i64())
                    .or(ctx.chat_id),
                model: args
                    .get("model")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string),
                execution_mode,
                script_program,
                script_args,
                script_cwd,
                workflow_json,
            };
            store.cron_jobs.insert(id.clone(), job.clone());
            HermesToolResult::ok(
                "cronjob_manage",
                format!("Created cron job '{name}' ({id}) next_run={next_run:?}"),
                Some(json!({ "id": id, "job": job })),
            )
        }
        "list" => {
            let mut jobs: Vec<Value> = store
                .cron_jobs
                .values()
                .filter_map(|j| serde_json::to_value(j).ok())
                .collect();
            let wf_jobs = super::workflow_tools::list_workflow_jobs_for_cron_merge(ctx);
            jobs.extend(wf_jobs);
            HermesToolResult::ok(
                "cronjob_manage",
                serde_json::to_string_pretty(&jobs).unwrap_or_default(),
                Some(json!({ "jobs": jobs })),
            )
        }
        "get" | "history" | "preview" => {
            let Some(id) = args.get("id").and_then(|v| v.as_str()) else {
                return HermesToolResult::err("cronjob_manage", "Missing required 'id'");
            };
            let Some(job) = store.cron_jobs.get(id) else {
                return HermesToolResult::err(
                    "cronjob_manage",
                    format!("Cron job '{id}' not found"),
                );
            };
            if action == "preview" {
                let summary = job.routine.preview_next_7_days(Utc::now());
                let summary_json = serde_json::json!({"scheduled_fires_next_7_days": summary.scheduled_fires_next_7_days, "fires_on_weekend": summary.fires_on_weekend, "fires_overnight": summary.fires_overnight, });
                return HermesToolResult::ok(
                    "cronjob_manage",
                    serde_json::to_string_pretty(&summary_json).unwrap_or_default(),
                    Some(summary_json),
                );
            }
            if action == "history" {
                return HermesToolResult::ok(
                    "cronjob_manage",
                    serde_json::to_string_pretty(&job.routine.execution_records)
                        .unwrap_or_default(),
                    Some(json!({ "id": id, "history": job.routine.execution_records })),
                );
            }
            HermesToolResult::ok(
                "cronjob_manage",
                serde_json::to_string_pretty(job).unwrap_or_default(),
                Some(serde_json::to_value(job).unwrap_or_default()),
            )
        }
        "pause" | "resume" => {
            let Some(id) = args.get("id").and_then(|v| v.as_str()) else {
                return HermesToolResult::err("cronjob_manage", "Missing required 'id'");
            };
            let Some(job) = store.cron_jobs.get_mut(id) else {
                return HermesToolResult::err(
                    "cronjob_manage",
                    format!("Cron job '{id}' not found"),
                );
            };
            let enabled = action == "resume";
            job.routine.toggle_enabled(enabled);
            HermesToolResult::ok(
                "cronjob_manage",
                format!("Cron job '{id}' enabled={enabled}"),
                Some(json!({ "id": id, "enabled": enabled })),
            )
        }
        "delete" => {
            let Some(id) = args.get("id").and_then(|v| v.as_str()) else {
                return HermesToolResult::err("cronjob_manage", "Missing required 'id'");
            };
            let removed = store.cron_jobs.remove(id);
            if removed.is_none() {
                return HermesToolResult::err(
                    "cronjob_manage",
                    format!("Cron job '{id}' not found"),
                );
            }
            HermesToolResult::ok(
                "cronjob_manage",
                format!("Deleted cron job '{id}'"),
                Some(json!({ "deleted": id })),
            )
        }
        _ => HermesToolResult::err(
            "cronjob_manage",
            format!("Unsupported cron action '{action}'"),
        ),
    }
}

// ----------------------------------------------------------------------------
// 3. All 14 Kanban Tools
// ----------------------------------------------------------------------------

async fn tool_kanban(name: &str, args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    if let Some(bridge) = &ctx.state_bridge {
        return match bridge.kanban_op(name, &args).await {
            Ok(val) => HermesToolResult::ok(
                name,
                serde_json::to_string_pretty(&val).unwrap_or_default(),
                Some(val),
            ),
            Err(e) => HermesToolResult::err(name, e),
        };
    }

    let Ok(mut store) = ctx.agentic_store.lock() else {
        return HermesToolResult::err(name, "LocalAgenticStore lock poisoned");
    };

    match name {
        "kanban_list_boards" => {
            let mut boards: Vec<&KanbanBoard> = store.boards.values().collect();
            boards.sort_by(|a, b| a.created_at.cmp(&b.created_at));
            HermesToolResult::ok(
                name,
                serde_json::to_string_pretty(&boards).unwrap_or_default(),
                Some(json!({ "boards": boards })),
            )
        }
        "kanban_create_board" => {
            let Some(b_name) = args
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return HermesToolResult::err(name, "Missing required 'name'");
            };
            let cols: Vec<String> = args
                .get("columns")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(ToString::to_string))
                        .collect()
                })
                .filter(|v: &Vec<String>| !v.is_empty())
                .unwrap_or_else(|| {
                    vec![
                        "Backlog".into(),
                        "Todo".into(),
                        "In Progress".into(),
                        "Review".into(),
                        "Done".into(),
                    ]
                });
            let board = KanbanBoard {
                id: format!("board_{}", uuid::Uuid::new_v4().simple()),
                name: b_name.to_string(),
                description: args
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .into(),
                columns: cols,
                created_at: Utc::now(),
            };
            store.boards.insert(board.id.clone(), board.clone());
            HermesToolResult::ok(
                name,
                format!("Created Kanban board '{}' ({})", board.name, board.id),
                Some(serde_json::to_value(&board).unwrap_or_default()),
            )
        }
        "kanban_get_board" => {
            let Some(board_id) = args.get("board_id").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'board_id'");
            };
            let Some(board) = store.boards.get(board_id).cloned() else {
                return HermesToolResult::err(name, format!("Board '{board_id}' not found"));
            };
            let mut cards: Vec<&KanbanCard> = store
                .cards
                .values()
                .filter(|c| c.board_id == board_id)
                .collect();
            cards.sort_by_key(|c| c.position);
            let payload = json!({ "board": board, "cards": cards });
            HermesToolResult::ok(
                name,
                serde_json::to_string_pretty(&payload).unwrap_or_default(),
                Some(payload),
            )
        }
        "kanban_create_card" => {
            let Some(board_id) = args.get("board_id").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'board_id'");
            };
            let Some(title) = args.get("title").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'title'");
            };
            let default_col = store
                .boards
                .get(board_id)
                .and_then(|b| b.columns.first().cloned())
                .unwrap_or_else(|| "Todo".into());
            if !store.boards.contains_key(board_id) {
                return HermesToolResult::err(name, format!("Board '{board_id}' not found"));
            }
            let column = args
                .get("column")
                .and_then(|v| v.as_str())
                .unwrap_or(&default_col)
                .to_string();
            let pos = store
                .cards
                .values()
                .filter(|c| c.board_id == board_id && c.column == column)
                .count();
            let labels = args
                .get("labels")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let now = Utc::now();
            let card = KanbanCard {
                id: format!("card_{}", uuid::Uuid::new_v4().simple()),
                board_id: board_id.to_string(),
                column,
                position: pos,
                title: title.to_string(),
                description: args
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .into(),
                priority: args
                    .get("priority")
                    .and_then(|v| v.as_str())
                    .unwrap_or("medium")
                    .into(),
                labels,
                assignee: args
                    .get("assignee")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string),
                comments: Vec::new(),
                checklists: Vec::new(),
                created_at: now,
                updated_at: now,
            };
            store.cards.insert(card.id.clone(), card.clone());
            HermesToolResult::ok(
                name,
                format!(
                    "Created card '{}' ({}) in '{}'",
                    card.title, card.id, card.column
                ),
                Some(serde_json::to_value(&card).unwrap_or_default()),
            )
        }
        "kanban_get_card" => {
            let Some(card_id) = args.get("card_id").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'card_id'");
            };
            let Some(card) = store.cards.get(card_id) else {
                return HermesToolResult::err(name, format!("Card '{card_id}' not found"));
            };
            HermesToolResult::ok(
                name,
                serde_json::to_string_pretty(card).unwrap_or_default(),
                Some(serde_json::to_value(card).unwrap_or_default()),
            )
        }
        "kanban_update_card" => {
            let Some(card_id) = args.get("card_id").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'card_id'");
            };
            let Some(card) = store.cards.get_mut(card_id) else {
                return HermesToolResult::err(name, format!("Card '{card_id}' not found"));
            };
            if let Some(t) = args.get("title").and_then(|v| v.as_str()) {
                card.title = t.to_string();
            }
            if let Some(d) = args.get("description").and_then(|v| v.as_str()) {
                card.description = d.to_string();
            }
            if let Some(p) = args.get("priority").and_then(|v| v.as_str()) {
                card.priority = p.to_string();
            }
            if let Some(arr) = args.get("labels").and_then(|v| v.as_array()) {
                card.labels = arr
                    .iter()
                    .filter_map(|x| x.as_str().map(ToString::to_string))
                    .collect();
            }
            card.updated_at = Utc::now();
            HermesToolResult::ok(
                name,
                format!("Updated card '{}'", card.id),
                Some(serde_json::to_value(card).unwrap_or_default()),
            )
        }
        "kanban_move_card" => {
            let Some(card_id) = args.get("card_id").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'card_id'");
            };
            let Some(column) = args.get("column").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'column'");
            };
            let Some(card) = store.cards.get_mut(card_id) else {
                return HermesToolResult::err(name, format!("Card '{card_id}' not found"));
            };
            card.column = column.to_string();
            if let Some(pos) = args.get("position").and_then(|v| v.as_u64()) {
                card.position = pos as usize;
            }
            card.updated_at = Utc::now();
            HermesToolResult::ok(
                name,
                format!("Moved card '{}' to '{}'", card.id, card.column),
                Some(serde_json::to_value(card).unwrap_or_default()),
            )
        }
        "kanban_delete_card" => {
            let Some(card_id) = args.get("card_id").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'card_id'");
            };
            if store.cards.remove(card_id).is_none() {
                return HermesToolResult::err(name, format!("Card '{card_id}' not found"));
            }
            HermesToolResult::ok(
                name,
                format!("Deleted card '{card_id}'"),
                Some(json!({ "deleted": card_id })),
            )
        }
        "kanban_assign_card" => {
            let Some(card_id) = args.get("card_id").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'card_id'");
            };
            let Some(assignee) = args.get("assignee").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'assignee'");
            };
            let Some(card) = store.cards.get_mut(card_id) else {
                return HermesToolResult::err(name, format!("Card '{card_id}' not found"));
            };
            card.assignee = Some(assignee.to_string());
            card.updated_at = Utc::now();
            HermesToolResult::ok(
                name,
                format!("Assigned card '{card_id}' to '{assignee}'"),
                Some(serde_json::to_value(card).unwrap_or_default()),
            )
        }
        "kanban_add_comment" => {
            let Some(card_id) = args.get("card_id").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'card_id'");
            };
            let Some(body) = args.get("body").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'body'");
            };
            let author = args
                .get("author")
                .and_then(|v| v.as_str())
                .unwrap_or("hermes");
            let Some(card) = store.cards.get_mut(card_id) else {
                return HermesToolResult::err(name, format!("Card '{card_id}' not found"));
            };
            let comment = KanbanComment {
                id: format!("cmt_{}", uuid::Uuid::new_v4().simple()),
                author: author.to_string(),
                body: body.to_string(),
                created_at: Utc::now(),
            };
            card.comments.push(comment.clone());
            card.updated_at = Utc::now();
            HermesToolResult::ok(
                name,
                format!("Added comment {} to card '{card_id}'", comment.id),
                Some(serde_json::to_value(&comment).unwrap_or_default()),
            )
        }
        "kanban_list_comments" => {
            let Some(card_id) = args.get("card_id").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'card_id'");
            };
            let Some(card) = store.cards.get(card_id) else {
                return HermesToolResult::err(name, format!("Card '{card_id}' not found"));
            };
            HermesToolResult::ok(
                name,
                serde_json::to_string_pretty(&card.comments).unwrap_or_default(),
                Some(json!({ "card_id": card_id, "comments": card.comments })),
            )
        }
        "kanban_add_checklist" => {
            let Some(card_id) = args.get("card_id").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'card_id'");
            };
            let Some(title) = args.get("title").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'title'");
            };
            let items: Vec<KanbanChecklistItem> = args
                .get("items")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str())
                        .map(|t| KanbanChecklistItem {
                            text: t.to_string(),
                            checked: false,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let Some(card) = store.cards.get_mut(card_id) else {
                return HermesToolResult::err(name, format!("Card '{card_id}' not found"));
            };
            let checklist = KanbanChecklist {
                id: format!("chk_{}", uuid::Uuid::new_v4().simple()),
                title: title.to_string(),
                items,
            };
            card.checklists.push(checklist.clone());
            card.updated_at = Utc::now();
            HermesToolResult::ok(
                name,
                format!(
                    "Added checklist '{}' ({}) to card '{card_id}'",
                    checklist.title, checklist.id
                ),
                Some(serde_json::to_value(&checklist).unwrap_or_default()),
            )
        }
        "kanban_toggle_checklist" => {
            let Some(card_id) = args.get("card_id").and_then(|v| v.as_str()) else {
                return HermesToolResult::err(name, "Missing required 'card_id'");
            };
            let item_index = args.get("item_index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let checklist_id = args.get("checklist_id").and_then(|v| v.as_str());
            let explicit_checked = args.get("checked").and_then(|v| v.as_bool());

            let Some(card) = store.cards.get_mut(card_id) else {
                return HermesToolResult::err(name, format!("Card '{card_id}' not found"));
            };
            let chk = if let Some(cid) = checklist_id {
                card.checklists.iter_mut().find(|c| c.id == cid)
            } else {
                card.checklists.first_mut()
            };
            let Some(checklist) = chk else {
                return HermesToolResult::err(name, "Checklist not found on card");
            };
            let Some(item) = checklist.items.get_mut(item_index) else {
                return HermesToolResult::err(
                    name,
                    format!("Checklist item index {item_index} out of range"),
                );
            };
            item.checked = explicit_checked.unwrap_or(!item.checked);
            card.updated_at = Utc::now();
            HermesToolResult::ok(
                name,
                format!(
                    "Checklist item [{}] '{}' checked={}",
                    item_index, item.text, item.checked
                ),
                Some(serde_json::to_value(checklist).unwrap_or_default()),
            )
        }
        "kanban_search_cards" => {
            let q = args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let board_id = args.get("board_id").and_then(|v| v.as_str());
            let column = args.get("column").and_then(|v| v.as_str());
            let assignee = args.get("assignee").and_then(|v| v.as_str());
            let priority = args.get("priority").and_then(|v| v.as_str());

            let matches: Vec<&KanbanCard> = store
                .cards
                .values()
                .filter(|c| {
                    board_id.is_none_or(|b| c.board_id == b)
                        && column.is_none_or(|col| c.column.eq_ignore_ascii_case(col))
                        && assignee.is_none_or(|a| c.assignee.as_deref() == Some(a))
                        && priority.is_none_or(|p| c.priority.eq_ignore_ascii_case(p))
                        && (q.is_empty()
                            || c.title.to_ascii_lowercase().contains(&q)
                            || c.description.to_ascii_lowercase().contains(&q))
                })
                .collect();
            HermesToolResult::ok(
                name,
                serde_json::to_string_pretty(&matches).unwrap_or_default(),
                Some(json!({ "count": matches.len(), "cards": matches })),
            )
        }
        _ => HermesToolResult::err(name, format!("Unsupported Kanban tool '{name}'")),
    }
}

// ----------------------------------------------------------------------------
// 4. Clarify, Desktop UI, Computer Use, Voice, Connections, Reasoning, MCP
// ----------------------------------------------------------------------------

async fn tool_clarify(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(question) = args.get("question").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("clarify", "Missing required 'question'");
    };
    let options: Vec<String> = args
        .get("options")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();
    let allow_free_text = args
        .get("allow_free_text")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let multi_select = args
        .get("multi_select")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let prompt_id = format!("clarify_{}", uuid::Uuid::new_v4().simple());
    let buttons: Vec<HermesInlineButton> = options
        .iter()
        .enumerate()
        .map(|(idx, opt)| HermesInlineButton {
            label: opt.clone(),
            callback_data: format!("clarify:{prompt_id}:{idx}:{opt}"),
        })
        .collect();

    let action = HermesUiAction {
        action_type: "clarify_prompt".into(),
        payload: json!({"prompt_id": prompt_id, "question": question, "options": options, "allow_free_text": allow_free_text, "multi_select": multi_select, }),
    };
    ctx.emit_ui(&action);
    if let Some(bridge) = &ctx.state_bridge {
        let _ = bridge.emit_ui_action(action.clone()).await;
    }

    let mut formatted = question.to_string();
    if !options.is_empty() {
        formatted.push('\n');
        for (idx, opt) in options.iter().enumerate() {
            formatted.push_str(&format!("{}. {opt}\n", idx + 1));
        }
    }

    HermesToolResult::ok(
        "clarify",
        formatted,
        Some(json!({"prompt_id": prompt_id, "question": question, "options": options, "allow_free_text": allow_free_text, "multi_select": multi_select, })),
    )
    .with_ui_action(action)
    .with_inline_buttons(buttons)
}

async fn tool_desktop_ui_inspect(ctx: &HermesToolContext) -> HermesToolResult {
    if let Some(bridge) = &ctx.state_bridge {
        if let Ok(payload) = bridge.desktop_ui_inspect().await {
            return HermesToolResult::ok(
                "desktop_ui_inspect",
                serde_json::to_string_pretty(&payload).unwrap_or_default(),
                Some(payload),
            );
        }
    }
    let Ok(store) = ctx.agentic_store.lock() else {
        return HermesToolResult::err("desktop_ui_inspect", "LocalAgenticStore lock poisoned");
    };
    let payload = json!({"desktop_state": store.desktop_state, "recent_ui_actions": store.ui_action_log.iter().rev().take(10).collect::<Vec<_>>(), });
    HermesToolResult::ok(
        "desktop_ui_inspect",
        serde_json::to_string_pretty(&payload).unwrap_or_default(),
        Some(payload),
    )
}

async fn tool_desktop_ui_act(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(action_type) = args.get("action_type").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("desktop_ui_act", "Missing required 'action_type'");
    };
    let payload = args.get("payload").cloned().unwrap_or_else(|| json!({}));

    if let Ok(mut store) = ctx.agentic_store.lock() {
        store.desktop_state.last_action = Some(action_type.to_string());
        if let Some(dest) = payload.get("destination").and_then(|v| v.as_str()) {
            store.desktop_state.active_destination = dest.to_string();
        }
        if let Some(panel) = payload.get("panel").and_then(|v| v.as_str()) {
            if !store.desktop_state.open_panels.iter().any(|p| p == panel) {
                store.desktop_state.open_panels.push(panel.to_string());
            }
        }
    }

    let action = HermesUiAction {
        action_type: action_type.to_string(),
        payload: payload.clone(),
    };
    ctx.emit_ui(&action);
    if let Some(bridge) = &ctx.state_bridge {
        let _ = bridge.emit_ui_action(action.clone()).await;
    }

    HermesToolResult::ok(
        "desktop_ui_act",
        format!("Dispatched desktop UI action '{action_type}'"),
        Some(json!({ "action_type": action_type, "payload": payload })),
    )
    .with_ui_action(action)
}

const FORBIDDEN_CUA_TRUST_KEYS: &[&str] = &[
    "allowedroots",
    "allowed_roots",
    "approvenode",
    "approve_node",
    "permissionmode",
    "permission_mode",
    "bypassapprovals",
    "bypass_approvals",
    "usercontrolled",
    "user_controlled",
    "costcredits",
    "cost_credits",
    "walletbalance",
    "wallet_balance",
    "activeturnowner",
    "active_turn_owner",
    "overrideepoch",
    "override_epoch",
    "leasevalid",
    "lease_valid",
    "sessionid",
    "session_id",
    "approved",
    "bypass",
    "token",
    "authtoken",
    "auth_token",
    "guesttoken",
    "guest_token",
    "defaultselected",
    "default_selected",
    "teleportapproval",
    "teleport_approval",
    "acknowledgedsensitiveids",
    "acknowledged_sensitive_ids",
];

fn strip_forbidden_cua_keys(val: &mut Value) {
    match val {
        Value::Object(map) => {
            map.retain(|k, _| {
                if k.starts_with('_') {
                    return false;
                }
                let lower = k.to_ascii_lowercase();
                !FORBIDDEN_CUA_TRUST_KEYS.contains(&lower.as_str())
            });
            for v in map.values_mut() {
                strip_forbidden_cua_keys(v);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_forbidden_cua_keys(item);
            }
        }
        _ => {}
    }
}

/// Sanitizes LLM-supplied Computer-Use tool arguments by running the harness trust-field
/// sanitizer and recursively removing underscore-prefixed or trust-escalation keys.
fn sanitize_cua_tool_args(raw: &Value) -> Value {
    let mut cleaned = sanitize_tool_arguments(raw).value;
    strip_forbidden_cua_keys(&mut cleaned);
    cleaned
}

fn parse_cua_target_arg(args: &Value) -> std::result::Result<ActionTarget, String> {
    if let Some(target_val) = args.get("target").filter(|v| !v.is_null()) {
        if let Ok(parsed) = serde_json::from_value::<ActionTarget>(target_val.clone()) {
            if let ActionTarget::Window { pid, .. } = &parsed {
                if *pid == 0 {
                    return Err("target.pid must be a positive process ID".into());
                }
            }
            return Ok(parsed);
        }
        if let Some(obj) = target_val.as_object() {
            let kind = obj
                .get("kind")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase());
            match kind.as_deref() {
                Some("window") | None if obj.contains_key("pid") || obj.contains_key("window_id") => {
                    let pid = obj
                        .get("pid")
                        .and_then(Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok())
                        .filter(|&p| p > 0)
                        .ok_or_else(|| "target.pid must be a positive u32".to_string())?;
                    let window_id = obj
                        .get("window_id")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| "target.window_id must be a u64".to_string())?;
                    return Ok(ActionTarget::Window { pid, window_id });
                }
                Some("desktop") | None => {
                    let display_id = obj
                        .get("display_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("primary")
                        .to_string();
                    return Ok(ActionTarget::Desktop { display_id });
                }
                Some(other) => {
                    return Err(format!(
                        "Unsupported target.kind '{other}'; expected 'window' or 'desktop'"
                    ));
                }
            }
        }
        return Err("Invalid 'target' parameter: expected object {kind: 'window'|'desktop', ...}".into());
    }

    if let (Some(pid), Some(window_id)) = (
        args.get("pid")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&p| p > 0),
        args.get("window_id").and_then(Value::as_u64),
    ) {
        return Ok(ActionTarget::Window { pid, window_id });
    }

    let display_id = args
        .get("display_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("primary")
        .to_string();
    Ok(ActionTarget::Desktop { display_id })
}

fn parse_cua_delivery_arg(
    args: &Value,
    target: &ActionTarget,
) -> std::result::Result<InputDeliveryMode, String> {
    let raw = args
        .get("delivery")
        .or_else(|| args.get("delivery_mode"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    match raw.as_deref() {
        None | Some("") => match target {
            ActionTarget::Window { .. } => Ok(InputDeliveryMode::Background),
            ActionTarget::Desktop { .. } => Ok(InputDeliveryMode::Auto),
        },
        Some("auto") => Ok(InputDeliveryMode::Auto),
        Some("background") => Ok(InputDeliveryMode::Background),
        Some("foreground") => Ok(InputDeliveryMode::Foreground),
        Some(other) => Err(format!(
            "Unsupported delivery mode '{other}'; expected background|foreground|auto"
        )),
    }
}

fn parse_capture_mode_arg(args: &Value) -> std::result::Result<Option<WindowCaptureMode>, String> {
    match args.get("capture_mode") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let Some(raw) = v.as_str() else {
                return Err(
                    "Invalid 'capture_mode' parameter: expected string 'som', 'ax', or 'vision'"
                        .into(),
                );
            };
            if raw.trim().is_empty() {
                return Ok(None);
            }
            WindowCaptureMode::parse_opt(raw).map(Some).ok_or_else(|| {
                format!(
                    "Unsupported capture_mode '{}'; expected 'som', 'ax', or 'vision'",
                    raw.trim()
                )
            })
        }
    }
}

fn parse_crop_bounds_arg(args: &Value) -> std::result::Result<Option<[i32; 4]>, String> {
    let Some(val) = args.get("crop_bounds") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(arr) = val.as_array() else {
        return Err("Invalid 'crop_bounds': expected [x, y, width, height] integer array".into());
    };
    if arr.len() != 4 {
        return Err(format!(
            "Invalid 'crop_bounds': expected 4 integers [x, y, width, height], got {}",
            arr.len()
        ));
    }
    let mut out = [0i32; 4];
    for (idx, item) in arr.iter().enumerate() {
        let Some(num) = item.as_i64().and_then(|n| i32::try_from(n).ok()) else {
            return Err(format!(
                "Invalid 'crop_bounds[{idx}]': expected 32-bit integer"
            ));
        };
        out[idx] = num;
    }
    if out[2] <= 0 || out[3] <= 0 {
        return Err("Invalid 'crop_bounds': width and height must be positive integers".into());
    }
    Ok(Some(out))
}

fn build_cua_error_result(tool_name: &str, raw_err: &str) -> HermesToolResult {
    let safe_err = redact_cloud_secrets(raw_err);
    let (formatted, refusal) = format_cua_refusal_for_llm(&safe_err);
    let mut res = HermesToolResult::err(tool_name, formatted);
    if let Some(r) = refusal {
        res.structured = Some(json!({
            "ok": false,
            "refusal_code": r.code,
            "recommended_escalation": r.recommended_escalation,
            "escalation_guidance": r.guidance,
            "error": safe_err,
        }));
    }
    res
}

fn extract_node_id_arg(args: &Value) -> Option<String> {
    args.get("node_id")
        .or_else(|| args.get("device_id"))
        .or_else(|| args.get("computer_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "local" && *s != "local_desktop")
        .map(ToString::to_string)
}

async fn tool_computer_use(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let args = sanitize_cua_tool_args(&raw_args);
    let Some(action_name) = args.get("action").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("computer_use", "Missing required 'action'");
    };

    match action_name {
        "acquire_lease" => {
            let Ok(mut broker) = ctx.computer_broker.lock() else {
                return HermesToolResult::err("computer_use", "ComputerLeaseBroker lock poisoned");
            };
            let device_id = args
                .get("device_id")
                .and_then(|v| v.as_str())
                .unwrap_or("local_desktop");
            match broker.acquire_lease(&ctx.session_id, device_id) {
                Some(lease) => {
                    if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
                        let bound_chat_id = ctx.chat_id.and_then(|id| u64::try_from(id).ok());
                        coord.emit_takeover_state_changed(
                            ctx.session_id.clone(),
                            bound_chat_id,
                            lease.target_device_id.clone(),
                            StreamTargetKind::Desktop { display_id: None },
                            TakeoverController::Agent,
                        );
                    }
                    HermesToolResult::ok(
                        "computer_use",
                        format!(
                            "Acquired ComputerControlLease {} (gen={}, device={})",
                            lease.lease_id, lease.generation, lease.target_device_id
                        ),
                        Some(serde_json::to_value(&lease).unwrap_or_default()),
                    )
                }
                None => {
                    HermesToolResult::err("computer_use", "Failed to acquire ComputerControlLease")
                }
            }
        }
        "release_lease" => {
            let Ok(mut broker) = ctx.computer_broker.lock() else {
                return HermesToolResult::err("computer_use", "ComputerLeaseBroker lock poisoned");
            };
            let lease_id = args
                .get("lease_id")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
                .or_else(|| broker.active_lease().map(|l| l.lease_id.clone()))
                .unwrap_or_default();
            let ok = broker.release_lease(&lease_id);
            HermesToolResult::ok(
                "computer_use",
                format!("Released lease '{lease_id}': {ok}"),
                Some(json!({ "released": ok, "lease_id": lease_id })),
            )
        }
        "emergency_takeover" => {
            let Ok(mut broker) = ctx.computer_broker.lock() else {
                return HermesToolResult::err("computer_use", "ComputerLeaseBroker lock poisoned");
            };
            let generation = broker.emergency_takeover();
            if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
                let bound_chat_id = ctx.chat_id.and_then(|id| u64::try_from(id).ok());
                coord.emit_takeover_state_changed(
                    ctx.session_id.clone(),
                    bound_chat_id,
                    "local:desktop",
                    StreamTargetKind::Desktop { display_id: None },
                    TakeoverController::User,
                );
            }
            HermesToolResult::ok(
                "computer_use",
                format!(
                    "Emergency human takeover triggered; bumped generation fence to {generation}"
                ),
                Some(json!({ "generation": generation, "active": false })),
            )
        }
        "lease_status" => {
            let Ok(broker) = ctx.computer_broker.lock() else {
                return HermesToolResult::err("computer_use", "ComputerLeaseBroker lock poisoned");
            };
            let active = broker.is_lease_active();
            let generation = broker.current_generation();
            let lease = broker.active_lease().cloned();
            HermesToolResult::ok(
                "computer_use",
                format!("Computer lease active={active}, generation={generation}"),
                Some(json!({ "active": active, "generation": generation, "lease": lease })),
            )
        }
        "zoom" => {
            let (provider, user_id, bot_id) =
                match require_computer_provider_and_user("computer_use", ctx) {
                    Ok(v) => v,
                    Err(err_res) => return err_res,
                };
            let target = match parse_cua_target_arg(&args) {
                Ok(t) => t,
                Err(msg) => return HermesToolResult::err("computer_use", msg),
            };
            let (pid, window_id) = match target {
                ActionTarget::Window { pid, window_id } => (pid, Some(window_id)),
                ActionTarget::Desktop { .. } => {
                    let Some(pid) = args
                        .get("pid")
                        .and_then(Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok())
                        .filter(|&p| p > 0)
                    else {
                        return HermesToolResult::err(
                            "computer_use",
                            "action='zoom' requires target={kind:'window', pid, window_id} or positive 'pid'",
                        );
                    };
                    (pid, args.get("window_id").and_then(Value::as_u64))
                }
            };
            let capture_mode = match parse_capture_mode_arg(&args) {
                Ok(Some(m)) => Some(m),
                Ok(None) => Some(WindowCaptureMode::Vision),
                Err(msg) => return HermesToolResult::err("computer_use", msg),
            };
            let crop_bounds = match parse_crop_bounds_arg(&args) {
                Ok(b) => b,
                Err(msg) => return HermesToolResult::err("computer_use", msg),
            };
            let max_depth = args
                .get("max_depth")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .map(|d| d.clamp(1, 24));
            let include_screenshot = args
                .get("include_screenshot")
                .and_then(Value::as_bool)
                .or(Some(true));
            let node_id = extract_node_id_arg(&args);
            match CuaExecutor::get_window_state_with_mode_via_provider(
                provider.as_ref(),
                user_id,
                bot_id,
                node_id,
                ctx.session_id.clone(),
                pid,
                window_id,
                max_depth,
                include_screenshot,
                capture_mode,
                crop_bounds,
            )
            .await
            {
                Ok(out) => cua_json_output_to_tool_result("computer_use", "snapshot", out),
                Err(err) => build_cua_error_result("computer_use", &err.to_string()),
            }
        }
        "verify_state" => {
            let mut verify_args = args.clone();
            if let Ok(ActionTarget::Window { pid, window_id }) = parse_cua_target_arg(&args) {
                if let Some(map) = verify_args.as_object_mut() {
                    map.entry("pid".to_string()).or_insert_with(|| json!(pid));
                    map.entry("window_id".to_string())
                        .or_insert_with(|| json!(window_id));
                }
            }
            let mut res = tool_computer_verify_state(verify_args, ctx).await;
            res.tool_name = "computer_use".to_string();
            res
        }
        "click"
        | "right_click"
        | "double_click"
        | "move"
        | "move_cursor"
        | "scroll"
        | "drag"
        | "type"
        | "type_string"
        | "key"
        | "key_press"
        | "hotkey"
        | "press"
        | "set_value"
        | "focus"
        | "screenshot"
        | "wait"
        | "activate"
        | "focus_window"
        | "raise"
        | "targeted_action" => {
            let has_cua_v2_params = args.get("target").is_some_and(|v| !v.is_null())
                || args.get("delivery").is_some_and(|v| !v.is_null())
                || args.get("delivery_mode").is_some_and(|v| !v.is_null())
                || args.get("element_token").is_some_and(|v| !v.is_null())
                || args.get("expected_frame_id").is_some_and(|v| !v.is_null())
                || args.get("pid").is_some_and(|v| !v.is_null())
                || args.get("window_id").is_some_and(|v| !v.is_null())
                || args.get("end_x").is_some_and(|v| !v.is_null())
                || args.get("end_y").is_some_and(|v| !v.is_null())
                || args.get("scroll_x").is_some_and(|v| !v.is_null())
                || args.get("scroll_y").is_some_and(|v| !v.is_null())
                || args
                    .get("modifiers")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
                || matches!(
                    action_name,
                    "move"
                        | "type"
                        | "key"
                        | "drag"
                        | "hotkey"
                        | "activate"
                        | "focus_window"
                        | "raise"
                        | "press"
                        | "focus"
                        | "set_value"
                        | "double_click"
                        | "right_click"
                        | "scroll"
                        | "targeted_action"
                );

            let (lease, generation) = {
                let Ok(broker) = ctx.computer_broker.lock() else {
                    return HermesToolResult::err(
                        "computer_use",
                        "ComputerLeaseBroker lock poisoned",
                    );
                };
                let Some(lease) = broker.active_lease().cloned() else {
                    return HermesToolResult::err(
                        "computer_use",
                        "No active ComputerControlLease; call computer_use(action='acquire_lease') first",
                    );
                };
                (lease, broker.current_generation())
            };

            if let Err(err) = CuaExecutor::validate_fenced_lease(&lease, generation) {
                return HermesToolResult::err("computer_use", err.to_string());
            }

            if action_name != "screenshot"
                && action_name != "wait"
                && matches!(
                    ctx.bot_access_level,
                    Some(fabushi_harness::security::BotAccessLevel::Ask)
                )
            {
                let summary = format!("computer_use({action_name}): {}", args);
                let detailed = super::security::DetailedRiskAssessment {
                    assessment: super::security::RiskAssessment::Caution,
                    rule_id: Some("caution_computer_use_input".to_string()),
                    category: Some("computer_use".to_string()),
                    reason: Some(format!(
                        "Desktop GUI input action '{action_name}' requires user approval in Ask mode"
                    )),
                };
                match super::approval_gate::require_live_tool_approval(
                    "computer_use",
                    &summary,
                    &detailed,
                    None,
                    ctx,
                )
                .await
                {
                    Ok(Some(prompt_res)) => return prompt_res,
                    Ok(None) => {}
                    Err(denied) => return HermesToolResult::err("computer_use", denied),
                }
            }

            if has_cua_v2_params {
                let target = match parse_cua_target_arg(&args) {
                    Ok(t) => t,
                    Err(msg) => return HermesToolResult::err("computer_use", msg),
                };
                let delivery = match parse_cua_delivery_arg(&args, &target) {
                    Ok(d) => d,
                    Err(msg) => return HermesToolResult::err("computer_use", msg),
                };
                let effective_action = if action_name == "targeted_action" {
                    let Some(sub) = args
                        .get("sub_action")
                        .or_else(|| args.get("op"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        return HermesToolResult::err(
                            "computer_use",
                            "targeted_action requires 'sub_action' or 'op' (e.g. press, click, right_click, double_click, move, scroll, drag, type, key, hotkey, focus, set_value)",
                        );
                    };
                    sub.to_string()
                } else {
                    match action_name {
                        "move_cursor" => "move".to_string(),
                        "key_press" => "key".to_string(),
                        "type_string" => "type".to_string(),
                        other => other.to_string(),
                    }
                };
                let element_token = args
                    .get("element_token")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let x = args
                    .get("x")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok());
                let y = args
                    .get("y")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok());
                let end_x = args
                    .get("end_x")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok());
                let end_y = args
                    .get("end_y")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok());
                let scroll_x = args
                    .get("scroll_x")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok());
                let scroll_y = args
                    .get("scroll_y")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok());
                let text = args
                    .get("text")
                    .or_else(|| args.get("value"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let key = args
                    .get("key")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let modifiers: Vec<String> = args
                    .get("modifiers")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::trim))
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let expected_frame_id = args.get("expected_frame_id").and_then(Value::as_u64);

                let Some((provider, user_id)) =
                    ctx.computer_provider.as_ref().zip(ctx.user_id)
                else {
                    return HermesToolResult::err("computer_use", CUA_BACKEND_UNAVAILABLE_ERR);
                };
                let bot_id = ctx.bot_id.and_then(|id| u64::try_from(id).ok());
                let explicit_node = extract_node_id_arg(&args);
                let resolved_node = if explicit_node.is_some() {
                    explicit_node
                } else {
                    provider
                        .list_computers(user_id, bot_id)
                        .await
                        .ok()
                        .and_then(|nodes| {
                            super::toolsets::select_default_computer_node(&nodes)
                                .map(|n| n.node_id.clone())
                        })
                };
                let targeted_req = TargetedCuaRequest {
                    session_id: ctx.session_id.clone(),
                    target: target.clone(),
                    delivery,
                    action: effective_action,
                    element_token,
                    x,
                    y,
                    end_x,
                    end_y,
                    scroll_x,
                    scroll_y,
                    text,
                    key,
                    modifiers,
                    expected_frame_id,
                };
                let step_started = std::time::Instant::now();
                let bound_chat_id = ctx.chat_id.and_then(|id| u64::try_from(id).ok());
                let stream_target = action_target_to_stream_target(&target, &args);
                let target_node_label = resolved_node
                    .clone()
                    .unwrap_or_else(|| lease.target_device_id.clone());
                if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
                    coord.emit_stream_opened(
                        ctx.session_id.clone(),
                        bound_chat_id,
                        target_node_label.clone(),
                        stream_target.clone(),
                        None,
                        WindowStreamMode::Watch,
                        Some("native".to_string()),
                    );
                    if let (Some(cx), Some(cy)) = (x, y) {
                        coord.emit_agent_cursor_moved(
                            ctx.session_id.clone(),
                            bound_chat_id,
                            target_node_label.clone(),
                            stream_target.clone(),
                            AgentCursorPresenceDto {
                                session_id: ctx.session_id.clone(),
                                label: ctx
                                    .bot_name
                                    .clone()
                                    .unwrap_or_else(|| "Fabushi Agent".to_string()),
                                x: cx,
                                y: cy,
                                nx: 0.0,
                                ny: 0.0,
                                shape: "pointer".to_string(),
                                badge: Some("AI".to_string()),
                                active_action: Some(targeted_req.action.clone()),
                                is_human: false,
                                updated_at_ms: Utc::now().timestamp_millis(),
                            },
                        );
                    }
                }
                return match CuaExecutor::execute_targeted_action_via_provider(
                    &targeted_req,
                    &lease,
                    generation,
                    provider.as_ref(),
                    user_id,
                    bot_id,
                    resolved_node,
                )
                .await
                {
                    Ok(out) => {
                        let out_node_id = if out.node_id.trim().is_empty() {
                            target_node_label.clone()
                        } else {
                            out.node_id.clone()
                        };
                        if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
                            let _ = coord.record_trajectory_step_for_scope(
                                bound_chat_id,
                                &out_node_id,
                                &stream_target.display_label(),
                                TrajectoryStepDto {
                                    step_index: 0,
                                    timestamp_ms: Utc::now().timestamp_millis(),
                                    action_name: targeted_req.action.clone(),
                                    target_summary: stream_target.display_label(),
                                    cursor_x: x,
                                    cursor_y: y,
                                    delivery_mode: delivery,
                                    before_frame_b64: None,
                                    after_frame_b64: out.frame_data_url.clone(),
                                    verify_passed: Some(out.ok),
                                    verify_summary: (!out.ok && !out.stderr.trim().is_empty())
                                        .then(|| redact_cloud_secrets(&out.stderr)),
                                    duration_ms: step_started.elapsed().as_millis() as u64,
                                },
                            );
                            if !out.ok {
                                if let Some(reason) =
                                    detect_cua_human_checkpoint_reason(&out.stderr)
                                {
                                    coord.emit_human_checkpoint(
                                        ctx.session_id.clone(),
                                        bound_chat_id,
                                        out_node_id,
                                        stream_target.clone(),
                                        reason,
                                        redact_cloud_secrets(&out.stderr),
                                    );
                                }
                            }
                        }
                        let mut res = exec_output_to_tool_result("computer_use", out);
                        if let Some(Value::Object(ref mut map)) = res.structured {
                            map.insert("generation".into(), json!(generation));
                            map.insert("lease_id".into(), json!(lease.lease_id));
                            map.insert(
                                "target".into(),
                                serde_json::to_value(&target).unwrap_or(Value::Null),
                            );
                            map.insert("delivery".into(), json!(delivery.as_str()));
                        }
                        res
                    }
                    Err(e) => {
                        let err_str = e.to_string();
                        if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
                            if let Some(reason) = detect_cua_human_checkpoint_reason(&err_str) {
                                coord.emit_human_checkpoint(
                                    ctx.session_id.clone(),
                                    bound_chat_id,
                                    target_node_label,
                                    stream_target,
                                    reason,
                                    redact_cloud_secrets(&err_str),
                                );
                            }
                        }
                        build_cua_error_result("computer_use", &err_str)
                    }
                };
            }

            let cua = match action_name {
                "click" => CuaAction::Click {
                    x: args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                    y: args.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                    button: args
                        .get("button")
                        .and_then(|v| v.as_str())
                        .unwrap_or("left")
                        .into(),
                },
                "move_cursor" => CuaAction::MoveCursor {
                    x: args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                    y: args.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                },
                "key_press" => CuaAction::KeyPress {
                    key: args
                        .get("key")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Return")
                        .into(),
                },
                "type_string" => CuaAction::TypeString {
                    text: args
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .into(),
                },
                "screenshot" => CuaAction::TakeScreenshot,
                "wait" => CuaAction::Wait {
                    wait_ms: args.get("wait_ms").and_then(|v| v.as_u64()).unwrap_or(250) as u32,
                },
                _ => unreachable!(),
            };

            // Route through real ComputerCloudProvider when available and a remote/local computer is online.
            if let (Some(provider), Some(user_id)) = (ctx.computer_provider.as_ref(), ctx.user_id) {
                let bot_id = ctx.bot_id.and_then(|id| u64::try_from(id).ok());
                let explicit_node = extract_node_id_arg(&args);

                let resolved_node = if explicit_node.is_some() {
                    explicit_node
                } else {
                    match provider.list_computers(user_id, bot_id).await {
                        Ok(nodes) => super::toolsets::select_default_computer_node(&nodes)
                            .map(|n| n.node_id.clone()),
                        Err(err) => {
                            return HermesToolResult::err(
                                "computer_use",
                                redact_cloud_secrets(&err.to_string()),
                            );
                        }
                    }
                };

                if resolved_node.is_none() && !matches!(cua, CuaAction::Wait { .. }) {
                    return HermesToolResult::err("computer_use", CUA_BACKEND_UNAVAILABLE_ERR);
                }

                match CuaExecutor::execute_action_via_provider(
                    &cua,
                    &lease,
                    generation,
                    provider.as_ref(),
                    user_id,
                    bot_id,
                    resolved_node,
                )
                .await
                {
                    Ok(out) => {
                        let proto = CuaExecutor::action_to_protocol(&cua);
                        let mut res = exec_output_to_tool_result("computer_use", out);
                        if let Some(Value::Object(ref mut map)) = res.structured {
                            map.insert("generation".into(), json!(generation));
                            map.insert("lease_id".into(), json!(lease.lease_id));
                            map.insert(
                                "protocol_action".into(),
                                serde_json::to_value(&proto).unwrap_or(Value::Null),
                            );
                        }
                        return res;
                    }
                    Err(e) => {
                        return HermesToolResult::err(
                            "computer_use",
                            redact_cloud_secrets(&e.to_string()),
                        );
                    }
                }
            }

            // No remote computer backend attached: honestly fail instead of fabricating success.
            match CuaExecutor::execute_action_fenced(&cua, &lease, generation) {
                Ok(msg) => {
                    let proto = CuaExecutor::action_to_protocol(&cua);
                    HermesToolResult::ok(
                        "computer_use",
                        msg,
                        Some(
                            json!({"generation": generation, "lease_id": lease.lease_id, "protocol_action": proto, }),
                        ),
                    )
                }
                Err(e) => HermesToolResult::err("computer_use", e.to_string()),
            }
        }
        other => HermesToolResult::err(
            "computer_use",
            format!("Unknown computer_use action '{other}'"),
        ),
    }
}

fn require_computer_provider_and_user(
    tool_name: &str,
    ctx: &HermesToolContext,
) -> Result<(Arc<dyn ComputerCloudProvider>, u64, Option<u64>), HermesToolResult> {
    let Some(provider) = ctx.computer_provider.as_ref().map(Arc::clone) else {
        return Err(HermesToolResult::err(
            tool_name,
            "ComputerCloudProvider is not configured in HermesToolContext",
        ));
    };
    let Some(user_id) = ctx.user_id else {
        return Err(HermesToolResult::err(
            tool_name,
            "Missing user_id in HermesToolContext for computer operation",
        ));
    };
    let bot_id = ctx.bot_id.and_then(|id| u64::try_from(id).ok());
    Ok((provider, user_id, bot_id))
}

async fn tool_computer_list(ctx: &HermesToolContext) -> HermesToolResult {
    let Some(provider) = ctx.computer_provider.as_ref().map(Arc::clone) else {
        let lease = tool_computer_use(json!({ "action": "lease_status" }), ctx).await;
        let payload =
            json!({"fallback": "lease_status", "computers": [], "lease": lease.structured, });
        return HermesToolResult::ok(
            "computer_list",
            format!(
                "ComputerCloudProvider unavailable; fallback lease status: {}",
                lease.output
            ),
            Some(payload),
        );
    };

    let Some(user_id) = ctx.user_id else {
        return HermesToolResult::err(
            "computer_list",
            "Missing user_id in HermesToolContext for computer_list",
        );
    };
    let bot_id = ctx.bot_id.and_then(|id| u64::try_from(id).ok());

    match provider.list_computers(user_id, bot_id).await {
        Ok(nodes) => {
            let payload = json!({"count": nodes.len(), "computers": nodes, });
            HermesToolResult::ok("computer_list", payload.to_string(), Some(payload))
        }
        Err(err) => HermesToolResult::err("computer_list", redact_cloud_secrets(&err.to_string())),
    }
}

async fn tool_computer_bind(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let (provider, user_id, bot_id) = match require_computer_provider_and_user("computer_bind", ctx)
    {
        Ok(v) => v,
        Err(err_res) => return err_res,
    };
    let Some(bot_id) = bot_id else {
        return HermesToolResult::err(
            "computer_bind",
            "Missing active bot_id in HermesToolContext; cannot bind computer",
        );
    };

    let node_id = args
        .get("node_id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    match provider.bind_bot_computer(user_id, bot_id, node_id).await {
        Ok(node) => {
            let payload = json!({"bound": true, "bot_id": bot_id, "node": node, });
            HermesToolResult::ok("computer_bind", payload.to_string(), Some(payload))
        }
        Err(err) => HermesToolResult::err("computer_bind", redact_cloud_secrets(&err.to_string())),
    }
}

async fn tool_computer_configure_cloud(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let (provider, user_id, bot_id) =
        match require_computer_provider_and_user("computer_configure_cloud", ctx) {
            Ok(v) => v,
            Err(err_res) => return err_res,
        };

    let agent_endpoint_url = args
        .get("agent_endpoint_url")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let host_arg = args
        .get("host")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            agent_endpoint_url.as_deref().and_then(|url| {
                let no_scheme = url
                    .strip_prefix("https://")
                    .or_else(|| url.strip_prefix("http://"))?;
                let auth = no_scheme.split(['/', '?', '#']).next()?;
                let host_port = auth.rsplit('@').next().unwrap_or(auth);
                Some(
                    host_port
                        .rsplit_once(':')
                        .map(|(h, _)| h)
                        .unwrap_or(host_port)
                        .to_string(),
                )
            })
        });

    let Some(host) = host_arg else {
        return HermesToolResult::err(
            "computer_configure_cloud",
            "Missing required 'host' parameter",
        );
    };

    let Some(secret) = args
        .get("secret")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string)
    else {
        return HermesToolResult::err(
            "computer_configure_cloud",
            "Missing required non-empty 'secret' parameter",
        );
    };

    let auth_method = args
        .get("auth_method")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if agent_endpoint_url.is_some() {
                "agent_http_token".to_string()
            } else if secret.contains("-----BEGIN ") && secret.contains("PRIVATE KEY-----") {
                "ssh_private_key".to_string()
            } else {
                "ssh_password".to_string()
            }
        });

    let port = args
        .get("port")
        .and_then(|v| v.as_u64())
        .and_then(|p| u16::try_from(p).ok())
        .or_else(|| {
            agent_endpoint_url.as_deref().and_then(|url| {
                let no_scheme = url
                    .strip_prefix("https://")
                    .or_else(|| url.strip_prefix("http://"))?;
                let auth = no_scheme.split(['/', '?', '#']).next()?;
                let host_port = auth.rsplit('@').next().unwrap_or(auth);
                host_port
                    .rsplit_once(':')
                    .and_then(|(_, p)| p.parse::<u16>().ok())
            })
        })
        .unwrap_or_else(|| {
            if auth_method == "agent_http_token" {
                8080
            } else {
                22
            }
        });

    let username = args
        .get("username")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "root".to_string());

    let display_name = args
        .get("display_name")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("Cloud-{host}"));

    let workdir = args
        .get("workdir")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let bind_to_bot = args
        .get("bind_to_bot")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let node_id = args
        .get("node_id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let cfg = AgentCloudServerConfigInput {
        node_id,
        display_name,
        host,
        port,
        username,
        auth_method,
        secret,
        agent_endpoint_url,
        workdir,
        bind_to_bot,
    };

    match provider.configure_cloud_server(user_id, bot_id, cfg).await {
        Ok(node) => {
            let payload = json!({"node": node, "node_id": node.node_id, "display_name": node.display_name, "host": node.host, "online": node.online, "bound_to_this_bot": node.bound_to_this_bot, "run_policy": node.run_policy, "secret_redacted": true, });
            HermesToolResult::ok(
                "computer_configure_cloud",
                payload.to_string(),
                Some(payload),
            )
        }
        Err(err) => HermesToolResult::err(
            "computer_configure_cloud",
            redact_cloud_secrets(&err.to_string()),
        ),
    }
}

async fn tool_computer_exec(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let (provider, user_id, bot_id) = match require_computer_provider_and_user("computer_exec", ctx)
    {
        Ok(v) => v,
        Err(err_res) => return err_res,
    };

    let Some(command) = args
        .get("command")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("computer_exec", "Missing required 'command' parameter");
    };

    let node_id = args
        .get("node_id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let cwd = args
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(|v| v.as_u64())
        .map(|ms| ms.clamp(1_000, 120_000));

    let detailed = super::security::evaluate_command_risk_detailed(&command);
    let effective_detailed = if matches!(detailed.assessment, super::security::RiskAssessment::Safe)
        && matches!(
            ctx.bot_access_level,
            Some(fabushi_harness::security::BotAccessLevel::Ask)
        ) {
        let cmd_lower = command.trim().to_ascii_lowercase();
        let is_read_only = matches!(
            cmd_lower.split_whitespace().next().unwrap_or(""),
            "ls" | "pwd" | "whoami" | "id" | "uname" | "date" | "ps" | "df" | "du" | "env"
                | "ifconfig" | "ip" | "netstat" | "lsof" | "scutil" | "sw_vers" | "which"
        ) && !cmd_lower.contains('>')
            && !cmd_lower.contains('|');
        if is_read_only {
            detailed
        } else {
            super::security::DetailedRiskAssessment {
                assessment: super::security::RiskAssessment::Caution,
                rule_id: Some("caution_computer_exec".to_string()),
                category: Some("computer_exec".to_string()),
                reason: Some(format!(
                    "Shell command on bound computer requires user approval in Ask mode: {}",
                    command.chars().take(120).collect::<String>()
                )),
            }
        }
    } else {
        detailed
    };
    match super::approval_gate::require_live_tool_approval(
        "computer_exec",
        &command,
        &effective_detailed,
        cwd.as_deref(),
        ctx,
    )
    .await
    {
        Ok(Some(prompt_res)) => return prompt_res,
        Ok(None) => {}
        Err(denied) => return HermesToolResult::err("computer_exec", denied),
    }

    let req = AgentComputerExecInput {
        node_id,
        caller_bot_id: bot_id,
        op: "shell_exec".to_string(),
        command: Some(command),
        cwd,
        timeout_ms,
        ..Default::default()
    };

    match provider.execute_on_computer(user_id, req).await {
        Ok(out) => exec_output_to_tool_result("computer_exec", out),
        Err(err) => HermesToolResult::err("computer_exec", redact_cloud_secrets(&err.to_string())),
    }
}

async fn tool_computer_file(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let (provider, user_id, bot_id) = match require_computer_provider_and_user("computer_file", ctx)
    {
        Ok(v) => v,
        Err(err_res) => return err_res,
    };

    let op_raw = args
        .get("op")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let op = match op_raw.as_str() {
        "read" | "read_file" => "read_file",
        "write" | "write_file" => "write_file",
        "list" | "list_dir" => "list_dir",
        other => {
            return HermesToolResult::err(
                "computer_file",
                format!("Unsupported computer_file op '{other}'; expected read|write|list"),
            );
        }
    };

    let Some(path) = args
        .get("path")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("computer_file", "Missing required 'path' parameter");
    };

    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    if op == "write_file" && content.is_none() {
        return HermesToolResult::err(
            "computer_file",
            "Missing required 'content' parameter for write operation",
        );
    }

    let node_id = args
        .get("node_id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let targets_local_computer = node_id
        .as_deref()
        .is_none_or(|nid| nid == "local" || nid == "local_desktop" || nid.starts_with("local-"));
    if op == "write_file" {
        if targets_local_computer {
            let validation = ctx
                .security
                .read()
                .map_err(|_| "SecurityEngine lock poisoned".to_string())
                .and_then(|sec| {
                    let resolved = sec.validate_path(std::path::Path::new(&path))?;
                    let needs_approval = sec.requires_approval_for_write_path(&resolved);
                    Ok((resolved, needs_approval))
                });
            match validation {
                Ok((resolved, true)) => {
                    let path_str = resolved.display().to_string();
                    let detailed = super::security::DetailedRiskAssessment {
                        assessment: super::security::RiskAssessment::Caution,
                        rule_id: Some("caution_computer_file_write".to_string()),
                        category: Some("filesystem".to_string()),
                        reason: Some(format!(
                            "Writing local computer file outside workspace requires approval: {path_str}"
                        )),
                    };
                    match super::approval_gate::require_live_tool_approval(
                        "computer_file",
                        &path_str,
                        &detailed,
                        resolved.parent().and_then(|p| p.to_str()),
                        ctx,
                    )
                    .await
                    {
                        Ok(Some(prompt_res)) => return prompt_res,
                        Ok(None) => {}
                        Err(denied) => return HermesToolResult::err("computer_file", denied),
                    }
                }
                Ok((_, false)) => {}
                Err(reason) => return HermesToolResult::err("computer_file", reason),
            }
        } else if matches!(
            ctx.bot_access_level,
            Some(fabushi_harness::security::BotAccessLevel::Ask)
        ) {
            let detailed = super::security::DetailedRiskAssessment {
                assessment: super::security::RiskAssessment::Caution,
                rule_id: Some("caution_computer_file_write".to_string()),
                category: Some("filesystem".to_string()),
                reason: Some(format!(
                    "Writing file on bound computer requires user approval in Ask mode: {path}"
                )),
            };
            match super::approval_gate::require_live_tool_approval(
                "computer_file",
                &path,
                &detailed,
                None,
                ctx,
            )
            .await
            {
                Ok(Some(prompt_res)) => return prompt_res,
                Ok(None) => {}
                Err(denied) => return HermesToolResult::err("computer_file", denied),
            }
        }
    }

    let req = AgentComputerExecInput {
        node_id,
        caller_bot_id: bot_id,
        op: op.to_string(),
        path: Some(path),
        content,
        ..Default::default()
    };

    match provider.execute_on_computer(user_id, req).await {
        Ok(out) => exec_output_to_tool_result("computer_file", out),
        Err(err) => HermesToolResult::err("computer_file", redact_cloud_secrets(&err.to_string())),
    }
}

async fn tool_computer_screen(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let (provider, user_id, bot_id) =
        match require_computer_provider_and_user("computer_screen", ctx) {
            Ok(v) => v,
            Err(err_res) => return err_res,
        };

    let op_raw = args
        .get("op")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let op = match op_raw.as_str() {
        "capture" | "capture_screen" => "capture_screen",
        "click" => "click",
        "move" => "move",
        "type" => "type",
        "key" => "key",
        other => {
            return HermesToolResult::err(
                "computer_screen",
                format!(
                    "Unsupported computer_screen op '{other}'; expected capture|click|move|type|key"
                ),
            );
        }
    };

    let x = args
        .get("x")
        .and_then(|v| v.as_i64())
        .and_then(|n| i32::try_from(n).ok());
    let y = args
        .get("y")
        .and_then(|v| v.as_i64())
        .and_then(|n| i32::try_from(n).ok());
    let text = args
        .get("text")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let key = args
        .get("key")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if op == "type" && text.as_ref().is_none_or(|t| t.is_empty()) {
        return HermesToolResult::err(
            "computer_screen",
            "Missing required 'text' parameter for 'type' operation",
        );
    }
    if op == "key" && key.is_none() {
        return HermesToolResult::err(
            "computer_screen",
            "Missing required 'key' parameter for 'key' operation",
        );
    }

    let node_id = args
        .get("node_id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let req = AgentComputerExecInput {
        node_id,
        caller_bot_id: bot_id,
        op: op.to_string(),
        x,
        y,
        text,
        key,
        ..Default::default()
    };

    match provider.execute_on_computer(user_id, req).await {
        Ok(out) => exec_output_to_tool_result("computer_screen", out),
        Err(err) => {
            HermesToolResult::err("computer_screen", redact_cloud_secrets(&err.to_string()))
        }
    }
}

fn strip_frame_data_url_for_text_output(value: &Value) -> (Value, bool) {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            let mut stripped = false;
            for (k, v) in map {
                if k == "frame_data_url" {
                    if v.as_str().is_some_and(|s| !s.trim().is_empty()) {
                        stripped = true;
                        out.insert("screenshot_attached".into(), json!(true));
                    }
                    continue;
                }
                let (child, child_stripped) = strip_frame_data_url_for_text_output(v);
                if child_stripped {
                    stripped = true;
                }
                out.insert(k.clone(), child);
            }
            (Value::Object(out), stripped)
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            let mut stripped = false;
            for item in items {
                let (child, child_stripped) = strip_frame_data_url_for_text_output(item);
                if child_stripped {
                    stripped = true;
                }
                out.push(child);
            }
            (Value::Array(out), stripped)
        }
        other => (other.clone(), false),
    }
}

fn cua_json_output_to_tool_result(
    tool_name: &str,
    data_key: &str,
    out: AgentComputerExecOutput,
) -> HermesToolResult {
    let safe_stdout = redact_cloud_secrets(&out.stdout);
    let safe_stderr = redact_cloud_secrets(&out.stderr);
    if !out.ok {
        let base_err = if !safe_stderr.trim().is_empty() {
            format!(
                "exit_code={} on {}: {}",
                out.exit_code,
                out.node_id,
                safe_stderr.trim()
            )
        } else {
            format!(
                "Computer operation failed with exit_code={} on {}",
                out.exit_code, out.node_id
            )
        };
        let (err_msg, refusal) = format_cua_refusal_for_llm(&base_err);
        let mut payload_map = serde_json::Map::new();
        payload_map.insert("node_id".into(), json!(out.node_id));
        payload_map.insert("ok".into(), json!(false));
        payload_map.insert("exit_code".into(), json!(out.exit_code));
        payload_map.insert("stdout".into(), json!(safe_stdout));
        payload_map.insert("stderr".into(), json!(safe_stderr));
        payload_map.insert("executed_by".into(), json!(out.executed_by));
        if let Some(r) = refusal {
            payload_map.insert("refusal_code".into(), json!(r.code));
            payload_map.insert("recommended_escalation".into(), json!(r.recommended_escalation));
            payload_map.insert("escalation_guidance".into(), json!(r.guidance));
        }
        let mut res = HermesToolResult::err(tool_name, err_msg);
        res.structured = Some(Value::Object(payload_map));
        return res;
    }

    let parsed = serde_json::from_str::<Value>(&safe_stdout)
        .unwrap_or_else(|_| Value::String(safe_stdout.clone()));
    let mut obj = serde_json::Map::new();
    obj.insert("node_id".into(), json!(out.node_id));
    obj.insert("ok".into(), json!(true));
    obj.insert("executed_by".into(), json!(out.executed_by));
    obj.insert(data_key.into(), parsed);
    if let Some(frame) = out.frame_data_url {
        obj.insert("frame_data_url".into(), json!(frame));
    }
    let structured_payload = Value::Object(obj);
    let (mut text_payload, has_screenshot) =
        strip_frame_data_url_for_text_output(&structured_payload);
    if has_screenshot {
        if let Some(map) = text_payload.as_object_mut() {
            map.insert("screenshot_attached".into(), json!(true));
            map.insert(
                "screenshot_note".into(),
                json!("Visual screenshot attached in the following multimodal observation message; inspect it directly to read text, contacts, and UI elements."),
            );
        }
    }
    HermesToolResult::ok(tool_name, text_payload.to_string(), Some(structured_payload))
}

async fn tool_computer_capabilities(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let args = sanitize_cua_tool_args(&raw_args);
    let (provider, user_id, bot_id) =
        match require_computer_provider_and_user("computer_capabilities", ctx) {
            Ok(v) => v,
            Err(err_res) => return err_res,
        };
    let node_id = extract_node_id_arg(&args);
    match CuaExecutor::get_capabilities_via_provider(provider.as_ref(), user_id, bot_id, node_id)
        .await
    {
        Ok(out) => cua_json_output_to_tool_result("computer_capabilities", "capabilities", out),
        Err(err) => build_cua_error_result("computer_capabilities", &err.to_string()),
    }
}

async fn tool_computer_windows(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let args = sanitize_cua_tool_args(&raw_args);
    let (provider, user_id, bot_id) =
        match require_computer_provider_and_user("computer_windows", ctx) {
            Ok(v) => v,
            Err(err_res) => return err_res,
        };
    let node_id = extract_node_id_arg(&args);
    let pid = match args.get("pid") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_u64().and_then(|n| u32::try_from(n).ok()) {
            Some(p) if p > 0 => Some(p),
            _ => {
                return HermesToolResult::err(
                    "computer_windows",
                    "Invalid 'pid' parameter: expected positive integer",
                );
            }
        },
    };
    let include_apps = args
        .get("include_apps")
        .and_then(Value::as_bool)
        .unwrap_or(pid.is_none());

    let win_out = match CuaExecutor::list_windows_via_provider(
        provider.as_ref(),
        user_id,
        bot_id,
        node_id.clone(),
        pid,
    )
    .await
    {
        Ok(out) => out,
        Err(err) => {
            return build_cua_error_result("computer_windows", &err.to_string());
        }
    };

    if !win_out.ok {
        return cua_json_output_to_tool_result("computer_windows", "windows", win_out);
    }

    let safe_win_stdout = redact_cloud_secrets(&win_out.stdout);
    let windows_val = serde_json::from_str::<Value>(&safe_win_stdout)
        .unwrap_or_else(|_| Value::Array(Vec::new()));

    let apps_val = if include_apps {
        match CuaExecutor::list_apps_via_provider(
            provider.as_ref(),
            user_id,
            bot_id,
            Some(win_out.node_id.clone()),
        )
        .await
        {
            Ok(apps_out) if apps_out.ok => {
                let safe_apps = redact_cloud_secrets(&apps_out.stdout);
                serde_json::from_str::<Value>(&safe_apps).ok()
            }
            _ => None,
        }
    } else {
        None
    };

    let mut payload_map = serde_json::Map::new();
    payload_map.insert("node_id".into(), json!(win_out.node_id));
    payload_map.insert("ok".into(), json!(true));
    payload_map.insert("executed_by".into(), json!(win_out.executed_by));
    payload_map.insert("windows".into(), windows_val);
    if let Some(apps) = apps_val {
        payload_map.insert("apps".into(), apps);
    }
    let payload = Value::Object(payload_map);
    HermesToolResult::ok("computer_windows", payload.to_string(), Some(payload))
}

async fn tool_computer_window_state(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let args = sanitize_cua_tool_args(&raw_args);
    let (provider, user_id, bot_id) =
        match require_computer_provider_and_user("computer_window_state", ctx) {
            Ok(v) => v,
            Err(err_res) => return err_res,
        };
    let Some(pid) = args
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&p| p > 0)
    else {
        return HermesToolResult::err(
            "computer_window_state",
            "Missing required positive integer 'pid' parameter",
        );
    };
    let window_id = args.get("window_id").and_then(Value::as_u64);
    let max_depth = args
        .get("max_depth")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .map(|d| d.clamp(1, 24));
    let include_screenshot = args.get("include_screenshot").and_then(Value::as_bool);
    let capture_mode = match parse_capture_mode_arg(&args) {
        Ok(m) => m,
        Err(msg) => return HermesToolResult::err("computer_window_state", msg),
    };
    let crop_bounds = match parse_crop_bounds_arg(&args) {
        Ok(b) => b,
        Err(msg) => return HermesToolResult::err("computer_window_state", msg),
    };
    let node_id = extract_node_id_arg(&args);

    match CuaExecutor::get_window_state_with_mode_via_provider(
        provider.as_ref(),
        user_id,
        bot_id,
        node_id,
        ctx.session_id.clone(),
        pid,
        window_id,
        max_depth,
        include_screenshot,
        capture_mode,
        crop_bounds,
    )
    .await
    {
        Ok(out) => cua_json_output_to_tool_result("computer_window_state", "snapshot", out),
        Err(err) => build_cua_error_result("computer_window_state", &err.to_string()),
    }
}

async fn tool_computer_verify_state(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let args = sanitize_cua_tool_args(&raw_args);
    let (provider, user_id, bot_id) =
        match require_computer_provider_and_user("computer_verify_state", ctx) {
            Ok(v) => v,
            Err(err_res) => return err_res,
        };
    let Some(pid) = args
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&p| p > 0)
    else {
        return HermesToolResult::err(
            "computer_verify_state",
            "Missing required positive integer 'pid' parameter",
        );
    };
    let Some(window_id) = args.get("window_id").and_then(Value::as_u64) else {
        return HermesToolResult::err(
            "computer_verify_state",
            "Missing required integer 'window_id' parameter",
        );
    };
    let Some(raw_preds) = args.get("predicates") else {
        return HermesToolResult::err(
            "computer_verify_state",
            "Missing required 'predicates' array (1..=8 predicates)",
        );
    };
    let predicates: Vec<StatePredicateDto> = match serde_json::from_value(raw_preds.clone()) {
        Ok(p) => p,
        Err(err) => {
            return HermesToolResult::err(
                "computer_verify_state",
                format!("Invalid 'predicates' parameter: {err}"),
            );
        }
    };
    if predicates.is_empty() || predicates.len() > 8 {
        return HermesToolResult::err(
            "computer_verify_state",
            format!(
                "computer_verify_state requires between 1 and 8 predicates, got {}",
                predicates.len()
            ),
        );
    }
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .map(|ms| ms.min(30_000));
    let stable_samples = args
        .get("stable_samples")
        .and_then(Value::as_u64)
        .and_then(|n| u8::try_from(n).ok())
        .map(|s| s.clamp(1, 5));
    let include_screenshot = args.get("include_screenshot").and_then(Value::as_bool);
    let node_id = extract_node_id_arg(&args);

    match CuaExecutor::verify_state_via_provider(
        provider.as_ref(),
        user_id,
        bot_id,
        node_id,
        ctx.session_id.clone(),
        pid,
        window_id,
        &predicates,
        timeout_ms,
        stable_samples,
        include_screenshot,
    )
    .await
    {
        Ok(out) => cua_json_output_to_tool_result("computer_verify_state", "verification", out),
        Err(err) => build_cua_error_result("computer_verify_state", &err.to_string()),
    }
}

fn action_target_to_stream_target(target: &ActionTarget, args: &Value) -> StreamTargetKind {
    match target {
        ActionTarget::Window { pid, window_id } => {
            let app_name = args
                .get("app_name")
                .or_else(|| args.get("target").and_then(|t| t.get("app_name")))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let title = args
                .get("window_title")
                .or_else(|| args.get("target").and_then(|t| t.get("title")))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            StreamTargetKind::Window {
                pid: *pid,
                window_id: *window_id,
                app_name,
                title,
            }
        }
        ActionTarget::Desktop { display_id } => StreamTargetKind::Desktop {
            display_id: display_id.trim().parse::<u32>().ok(),
        },
    }
}

fn detect_cua_human_checkpoint_reason(raw: &str) -> Option<&'static str> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower.contains("captcha")
        || lower.contains("turnstile")
        || lower.contains("bot_check")
        || lower.contains("verify you are human")
    {
        Some("captcha_gate")
    } else if lower.contains("login")
        || lower.contains("sign in")
        || lower.contains("auth_required")
        || lower.contains("2fa")
        || lower.contains("mfa")
    {
        Some("login_wall")
    } else if lower.contains("payment") || lower.contains("checkout") {
        Some("payment_gate")
    } else if lower.contains("screen_locked") {
        Some("screen_locked")
    } else if lower.contains("approval_required") {
        Some("approval_pause")
    } else {
        None
    }
}

fn resolve_cua_coordinator(ctx: &HermesToolContext) -> Arc<LiveComputerUseCoordinator> {
    if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
        return Arc::clone(coord);
    }
    let gate = Arc::new(
        ComputerUsePolicyGate::new(
            ComputerUsePermissionMode::Standard,
            Arc::new(ApprovalLedger::new()),
        )
        .expect("Standard ComputerUsePolicyGate is always valid"),
    );
    let caps = LiveComputerUseCoordinator::build_host_capabilities(
        true,
        false,
        false,
        false,
        SidecarAvailability::Unavailable {
            reason: "default tool-context coordinator".to_string(),
            install_hint: "Attach LiveComputerUseCoordinator on HermesToolContext".to_string(),
        },
    );
    Arc::new(LiveComputerUseCoordinator::new(
        gate,
        caps,
        CuaDriverSidecarConfig::default(),
    ))
}

fn parse_sandbox_runtime_arg(raw: &str) -> Option<SandboxRuntimeKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "lume_macos" | "macos_vm" => Some(SandboxRuntimeKind::LumeMacOs),
        "lume_linux" | "linux_vm" => Some(SandboxRuntimeKind::LumeLinux),
        "docker" | "docker_container" => Some(SandboxRuntimeKind::DockerContainer),
        "podman" | "podman_container" => Some(SandboxRuntimeKind::PodmanContainer),
        _ => None,
    }
}

async fn tool_computer_sandbox(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let args = sanitize_cua_tool_args(&raw_args);
    let Some(action) = args
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err(
            "computer_sandbox",
            "Missing required 'action' (probe|list|status|create|start|stop|delete|attach_stream)",
        );
    };

    let runtime = match args.get("runtime").and_then(Value::as_str) {
        None => None,
        Some(raw_rt) => match parse_sandbox_runtime_arg(raw_rt) {
            Some(rt) => Some(rt),
            None => {
                return HermesToolResult::err(
                    "computer_sandbox",
                    format!(
                        "Invalid 'runtime' '{raw_rt}' (expected lume_macos|lume_linux|docker_container|podman_container)"
                    ),
                );
            }
        },
    };
    let target = match args.get("target").filter(|v| !v.is_null()) {
        None => None,
        Some(t) => match serde_json::from_value::<StreamTargetKind>(t.clone()) {
            Ok(parsed) => Some(parsed),
            Err(err) => {
                return HermesToolResult::err(
                    "computer_sandbox",
                    format!("Invalid 'target' StreamTargetKind: {err}"),
                );
            }
        },
    };

    let req = SandboxToolRequest {
        action: action.to_string(),
        runtime,
        name: args
            .get("name")
            .or_else(|| args.get("sandbox_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        image: args
            .get("image")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        cpu_cores: args
            .get("cpu_cores")
            .and_then(Value::as_u64)
            .and_then(|v| u8::try_from(v).ok()),
        memory_mb: args
            .get("memory_mb")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok()),
        disk_gb: args
            .get("disk_gb")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok()),
        host_port: args
            .get("host_port")
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok()),
        guest_port: args
            .get("guest_port")
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok()),
        use_gvisor_if_available: args.get("use_gvisor_if_available").and_then(Value::as_bool),
        target,
        // Always derive bound_chat_id strictly from host-trusted ctx.chat_id.
        bound_chat_id: ctx.chat_id.and_then(|id| u64::try_from(id).ok()),
    };

    let coord = resolve_cua_coordinator(ctx);
    match CuaExecutor::execute_sandbox_tool_via_coordinator(&coord, &ctx.session_id, &req, &args)
        .await
    {
        Ok(payload) => HermesToolResult::ok(
            "computer_sandbox",
            redact_cloud_secrets(&payload.to_string()),
            Some(payload),
        ),
        Err(err) => build_cua_error_result("computer_sandbox", &err.to_string()),
    }
}

async fn tool_computer_teleport_prepare(
    raw_args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    let args = sanitize_cua_tool_args(&raw_args);
    let Some(source_app) = args
        .get("source_app")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err(
            "computer_teleport_prepare",
            "Missing required non-empty 'source_app' parameter",
        );
    };
    let Some(target_sandbox_id) = args
        .get("target_sandbox_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err(
            "computer_teleport_prepare",
            "Missing required non-empty 'target_sandbox_id' parameter",
        );
    };
    let Some(raw_candidates) = args.get("candidates").and_then(Value::as_array) else {
        return HermesToolResult::err(
            "computer_teleport_prepare",
            "Missing required 'candidates' array",
        );
    };
    let mut candidates = Vec::with_capacity(raw_candidates.len());
    for (idx, item) in raw_candidates.iter().enumerate() {
        let Some(kind_str) = item.get("kind").and_then(Value::as_str) else {
            return HermesToolResult::err(
                "computer_teleport_prepare",
                format!("candidates[{idx}] missing required 'kind'"),
            );
        };
        let kind = match kind_str.trim().to_ascii_lowercase().as_str() {
            "file" => TeleportItemKind::File,
            "browser_profile" => TeleportItemKind::BrowserProfile,
            "app_workspace" => TeleportItemKind::AppWorkspace,
            "credential_secret" => TeleportItemKind::CredentialSecret,
            other => {
                return HermesToolResult::err(
                    "computer_teleport_prepare",
                    format!(
                        "candidates[{idx}] invalid kind '{other}' (expected file|browser_profile|app_workspace|credential_secret)"
                    ),
                );
            }
        };
        let label = item
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let path_hint = item
            .get("path_hint")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let size_bytes = item.get("size_bytes").and_then(Value::as_u64);
        let sensitive_hint = item
            .get("sensitive_hint")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        candidates.push(TeleportCandidateInput {
            kind,
            label,
            path_hint,
            size_bytes,
            sensitive_hint,
        });
    }

    let proposal = TeleportManifestProposalRequest {
        source_app: source_app.to_string(),
        target_sandbox_id: target_sandbox_id.to_string(),
        candidates,
    };
    let coord = resolve_cua_coordinator(ctx);
    match CuaExecutor::prepare_teleport_manifest_via_coordinator(
        &coord,
        &ctx.session_id,
        proposal,
        &args,
    ) {
        Ok(manifest) => {
            let payload = json!({
                "status": "awaiting_user_consent",
                "auto_approved": false,
                "notice": "All items start unchecked (default_selected=false). The user must explicitly review, acknowledge any sensitive items, and approve in Fabushi UI before any Teleport transfer can execute.",
                "manifest": manifest,
            });
            HermesToolResult::ok(
                "computer_teleport_prepare",
                payload.to_string(),
                Some(payload),
            )
        }
        Err(err) => build_cua_error_result("computer_teleport_prepare", &err.to_string()),
    }
}

async fn tool_computer_trajectory(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let args = sanitize_cua_tool_args(&raw_args);
    let trajectory_id = args
        .get("trajectory_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let node_id = args
        .get("node_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let explicit_chat_id = args.get("chat_id").and_then(Value::as_u64);
    let effective_chat_id = if trajectory_id.is_some() || node_id.is_some() {
        explicit_chat_id
    } else {
        explicit_chat_id.or_else(|| ctx.chat_id.and_then(|id| u64::try_from(id).ok()))
    };

    let coord = resolve_cua_coordinator(ctx);
    match CuaExecutor::summarize_trajectories_via_coordinator(
        &coord,
        &ctx.session_id,
        effective_chat_id,
        node_id,
        trajectory_id,
        &args,
    ) {
        Ok(payload) => HermesToolResult::ok(
            "computer_trajectory",
            redact_cloud_secrets(&payload.to_string()),
            Some(payload),
        ),
        Err(err) => build_cua_error_result("computer_trajectory", &err.to_string()),
    }
}

fn exec_output_to_tool_result(tool_name: &str, out: AgentComputerExecOutput) -> HermesToolResult {
    let safe_out = AgentComputerExecOutput {
        node_id: out.node_id,
        ok: out.ok,
        exit_code: out.exit_code,
        stdout: redact_cloud_secrets(&out.stdout),
        stderr: redact_cloud_secrets(&out.stderr),
        entries: out.entries,
        frame_data_url: out.frame_data_url,
        executed_by: out.executed_by,
    };
    let mut structured_payload = serde_json::to_value(&safe_out).unwrap_or_else(|_| {
        json!({"node_id": safe_out.node_id, "ok": safe_out.ok, "exit_code": safe_out.exit_code, })
    });

    if safe_out.ok {
        let (mut text_payload, has_screenshot) =
            strip_frame_data_url_for_text_output(&structured_payload);
        if has_screenshot {
            if let Some(map) = text_payload.as_object_mut() {
                map.insert("screenshot_attached".into(), json!(true));
                map.insert(
                    "screenshot_note".into(),
                    json!("Visual screenshot attached in the following multimodal observation message; inspect it directly to read text, contacts, and UI elements."),
                );
            }
        }
        HermesToolResult::ok(tool_name, text_payload.to_string(), Some(structured_payload))
    } else {
        let base_err = if !safe_out.stderr.trim().is_empty() {
            format!(
                "exit_code={} on {}: {}",
                safe_out.exit_code,
                safe_out.node_id,
                safe_out.stderr.trim()
            )
        } else {
            format!(
                "Command/operation failed on {} with exit_code={}",
                safe_out.node_id, safe_out.exit_code
            )
        };
        let (err_msg, refusal) = format_cua_refusal_for_llm(&base_err);
        if let (Some(r), Some(map)) = (refusal, structured_payload.as_object_mut()) {
            map.insert("refusal_code".into(), json!(r.code));
            map.insert("recommended_escalation".into(), json!(r.recommended_escalation));
            map.insert("escalation_guidance".into(), json!(r.guidance));
        }
        let mut res = HermesToolResult::err(tool_name, err_msg);
        res.structured = Some(structured_payload);
        res
    }
}

fn tool_voice_session(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("status");
    let Ok(mut talk) = ctx.talk_coordinator.lock() else {
        return HermesToolResult::err("voice_session", "TalkCoordinator lock poisoned");
    };
    match action {
        "status" => {}
        "start" => {
            if let Err(e) = talk.transition(TalkSessionState::Listening) {
                return HermesToolResult::err("voice_session", e);
            }
        }
        "barge_in" => {
            talk.handle_barge_in();
        }
        "resume" => {
            talk.resume_listening();
        }
        "close" => {
            talk.close();
        }
        other => {
            return HermesToolResult::err(
                "voice_session",
                format!("Unknown voice action '{other}'"),
            );
        }
    }
    HermesToolResult::ok(
        "voice_session",
        format!(
            "Talk session '{}' state={:?} gen={} buffered_chunks={}",
            talk.session_id,
            talk.state,
            talk.generation,
            talk.buffered_chunks_count()
        ),
        Some(
            json!({"session_id": talk.session_id, "state": talk.state, "generation": talk.generation, "signal_seq": talk.signal_seq, "buffered_chunks": talk.buffered_chunks_count(), }),
        ),
    )
}

fn mask_secret(secret: &str) -> String {
    let trimmed = secret.trim();
    if trimmed.len() <= 6 {
        return "****".into();
    }
    let prefix: String = trimmed.chars().take(4).collect();
    format!("{prefix}****")
}

#[derive(Debug, Clone)]
struct ClassifiedConnectorIssue {
    issue_kind: bot_browser::ConnectorIssueKind,
    status: &'static str,
    health_state: &'static str,
    error_code: &'static str,
    requires_reauth: bool,
    recovery_hint: &'static str,
}

fn classify_connector_error(err_msg: &str) -> Option<ClassifiedConnectorIssue> {
    let lower = err_msg.to_ascii_lowercase();
    if lower.contains("401")
        || lower.contains("bad credentials")
        || lower.contains("unauthorized")
        || lower.contains("invalid_auth")
        || lower.contains("invalid_grant")
        || lower.contains("token_expired")
        || lower.contains("token expired")
        || lower.contains("expired")
        || lower.contains("访问令牌缺失")
        || lower.contains("重新授权")
    {
        return Some(ClassifiedConnectorIssue {
            issue_kind: bot_browser::ConnectorIssueKind::AuthExpired,
            status: "needs_reauth",
            health_state: "needs_reauth",
            error_code: if lower.contains("bad credentials") || lower.contains("401") {
                "http_401_bad_credentials"
            } else {
                "token_expired"
            },
            requires_reauth: true,
            recovery_hint: "Click the connector card to refresh or re-authorize this connector.",
        });
    }
    if lower.contains("needs_sign_in")
        || lower.contains("has no active local credentials")
        || lower.contains("missing required")
        || lower.contains("oauth 2.0")
        || lower.contains("requires a valid bearer token")
        || lower.contains("not connected")
    {
        return Some(ClassifiedConnectorIssue {
            issue_kind: bot_browser::ConnectorIssueKind::NotConnected,
            status: "needs_sign_in",
            health_state: "needs_sign_in",
            error_code: "needs_sign_in",
            requires_reauth: true,
            recovery_hint: "Click the connector card to open the connector page and complete sign-in.",
        });
    }
    if lower.contains("choose repositories")
        || lower.contains("选择仓库")
        || lower.contains("resource not accessible by integration")
        || lower.contains("saml")
        || lower.contains("403")
        || (lower.contains("404") && lower.contains("repository"))
    {
        return Some(ClassifiedConnectorIssue {
            issue_kind: bot_browser::ConnectorIssueKind::MissingScope,
            status: "connected",
            health_state: "needs_scope",
            error_code: "missing_repo_scope",
            requires_reauth: true,
            recovery_hint: "Click the connector card to open the connector page and grant repository/scope permissions.",
        });
    }
    if lower.contains("unreachable")
        || lower.contains("timed out")
        || lower.contains("mcp handshake failed")
        || lower.contains("connection refused")
    {
        return Some(ClassifiedConnectorIssue {
            issue_kind: bot_browser::ConnectorIssueKind::ConnectionError,
            status: "error",
            health_state: "unreachable",
            error_code: "connector_unreachable",
            requires_reauth: false,
            recovery_hint: "Check the connector endpoint/service status in the connector page and retry.",
        });
    }
    None
}

fn canonical_native_connector_display(
    slug: &str,
) -> Option<(&'static str, &'static str, &'static str)> {
    match slug.trim().to_ascii_lowercase().as_str() {
        "github" => Some(("connector:github", "github", "GitHub")),
        "slack" => Some(("connector:slack", "slack", "Slack")),
        "discord" => Some(("connector:discord", "discord", "Discord")),
        "telegram" => Some(("connector:telegram", "telegram", "Telegram")),
        "whatsapp" => Some(("connector:whatsapp", "whatsapp", "WhatsApp")),
        "x" | "twitter" => Some(("connector:x", "x", "X")),
        "onepassword" | "1password" => Some(("connector:onepassword", "onepassword", "1Password")),
        "bitwarden" => Some(("connector:bitwarden", "bitwarden", "Bitwarden")),
        "protonpass" | "proton_pass" => Some(("connector:protonpass", "protonpass", "Proton Pass")),
        _ => None,
    }
}

fn resolve_connector_identity(
    query: &str,
    bridged: &[crate::mcp::ConnectedIntegrationSummary],
) -> (String, String, String, Option<String>) {
    let q = query.trim();
    let stripped = q.strip_prefix("connector:").unwrap_or(q);
    if let Some(integ) = bridged.iter().find(|i| {
        i.app_id.eq_ignore_ascii_case(q)
            || i.app_id
                .eq_ignore_ascii_case(&format!("connector:{stripped}"))
            || i.provider.eq_ignore_ascii_case(q)
            || i.provider.eq_ignore_ascii_case(stripped)
            || i.name.eq_ignore_ascii_case(q)
    }) {
        return (
            integ.app_id.clone(),
            integ.provider.clone(),
            integ.name.clone(),
            integ.account_label.clone(),
        );
    }
    if let Some((app_id, cid, name)) = canonical_native_connector_display(stripped) {
        return (app_id.to_string(), cid.to_string(), name.to_string(), None);
    }
    let clean_slug = stripped.to_ascii_lowercase();
    let app_id = if q.contains(':') {
        q.to_string()
    } else {
        format!("connector:{clean_slug}")
    };
    (app_id, clean_slug, stripped.to_string(), None)
}

fn emit_connector_reconnect_card(
    ctx: &HermesToolContext,
    app_id: &str,
    connector_id: &str,
    connector_name: &str,
    account_label: Option<String>,
    issue_kind: bot_browser::ConnectorIssueKind,
    error_code: Option<String>,
    reason: &str,
) -> Option<String> {
    let orch = ctx.bot_browser.as_ref()?;
    let card_id = orch.upsert_connector_action_card(
        ctx.session_id.clone(),
        ctx.chat_id,
        app_id.to_string(),
        connector_id.to_string(),
        connector_name.to_string(),
        account_label,
        issue_kind,
        error_code,
        reason.to_string(),
    );
    Some(card_id)
}

fn integration_summary_to_json(integ: &crate::mcp::ConnectedIntegrationSummary) -> Value {
    json!({
        "app_id": integ.app_id,
        "name": integ.name,
        "provider": integ.provider,
        "kind": integ.kind,
        "status": integ.status,
        "connected": integ.status.eq_ignore_ascii_case("connected"),
        "healthy": integ.is_healthy(),
        "health_state": integ.health_state,
        "requires_reauth": integ.requires_reauth,
        "error_code": integ.error_code,
        "last_error": integ.last_error,
        "recovery_hint": integ.recovery_hint,
        "account_label": integ.account_label,
        "endpoint": integ.endpoint,
        "transport": integ.transport,
        "tool_count": integ.tool_names.len(),
        "tools": integ.tool_names,
        "detail": integ.detail_summary,
        "source": "marketplace_mcp_bridge",
    })
}

async fn tool_manage_connections(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list")
        .to_ascii_lowercase();

    // Live Marketplace/MCP integrations bridged via shared McpRegistry (strictly non-secret),
    // including both healthy connectors and ones with live auth/scope/connection issues.
    let bridged_integrations = ctx
        .mcp_registry
        .read()
        .ok()
        .map(|reg| reg.list_integrations())
        .unwrap_or_default();

    if matches!(
        action.as_str(),
        "request_reconnect" | "prompt_reconnect" | "open_connector"
    ) {
        let Some(raw_name) = args
            .get("name")
            .or_else(|| args.get("provider"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return HermesToolResult::err(
                "manage_connections",
                "Missing required 'name' (e.g. 'github' or 'connector:github') for request_reconnect",
            );
        };
        let (app_id, connector_id, connector_name, account_label) =
            resolve_connector_identity(raw_name, &bridged_integrations);
        let existing = bridged_integrations
            .iter()
            .find(|i| i.app_id.eq_ignore_ascii_case(&app_id));

        let issue_kind = args
            .get("issue_kind")
            .and_then(|v| v.as_str())
            .map(bot_browser::ConnectorIssueKind::parse_loose)
            .unwrap_or_else(|| {
                if let Some(integ) = existing {
                    if integ.health_state.eq_ignore_ascii_case("needs_scope") {
                        bot_browser::ConnectorIssueKind::MissingScope
                    } else if integ.health_state.eq_ignore_ascii_case("needs_sign_in") {
                        bot_browser::ConnectorIssueKind::NotConnected
                    } else if integ.requires_reauth
                        || integ.health_state.eq_ignore_ascii_case("needs_reauth")
                    {
                        bot_browser::ConnectorIssueKind::AuthExpired
                    } else if integ.has_issue() {
                        bot_browser::ConnectorIssueKind::ConnectionError
                    } else {
                        bot_browser::ConnectorIssueKind::AuthExpired
                    }
                } else {
                    bot_browser::ConnectorIssueKind::NotConnected
                }
            });

        let reason = args
            .get("reason")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                existing
                    .and_then(|i| i.last_error.clone())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| match issue_kind {
                bot_browser::ConnectorIssueKind::AuthExpired => {
                    format!("{connector_name} 授权令牌已过期或失效，请重新连接或刷新授权。")
                }
                bot_browser::ConnectorIssueKind::NotConnected => {
                    format!("{connector_name} 连接器尚未完成授权连接，请打开连接器页面进行配置。")
                }
                bot_browser::ConnectorIssueKind::MissingScope => {
                    format!("{connector_name} 缺少目标仓库或权限范围授权，请打开连接器页面勾选权限并刷新。")
                }
                bot_browser::ConnectorIssueKind::ConnectionError => {
                    format!("{connector_name} 连接异常，请打开连接器页面检查状态并重试。")
                }
            });
        let error_code = existing
            .and_then(|i| i.error_code.clone())
            .or_else(|| Some(issue_kind.as_str().to_string()));

        let card_id = emit_connector_reconnect_card(
            ctx,
            &app_id,
            &connector_id,
            &connector_name,
            account_label.clone(),
            issue_kind,
            error_code.clone(),
            &reason,
        );
        let card_emitted = card_id.is_some();
        let payload = json!({"card_emitted": card_emitted, "card_id": card_id, "app_id": app_id, "connector_id": connector_id, "connector_name": connector_name, "account_label": account_label, "issue_kind": issue_kind.as_str(), "error_code": error_code, "reason": reason, });
        let msg = if card_emitted {
            format!(
                "Popped up an interactive reconnect card for '{connector_name}' ({app_id}) in chat so the user can jump directly to the connector page or refresh authorization."
            )
        } else {
            format!(
                "Connector '{connector_name}' ({app_id}) requires user action ({}): {reason}. Direct the user to Marketplace > Apps > {connector_name}.",
                issue_kind.as_str()
            )
        };
        return HermesToolResult::ok("manage_connections", msg, Some(payload));
    }

    let local_res = {
        let Ok(mut store) = ctx.agentic_store.lock() else {
            return HermesToolResult::err("manage_connections", "LocalAgenticStore lock poisoned");
        };

        match action.as_str() {
            "list" => {
                let mut list: Vec<Value> = Vec::new();
                let mut issues: Vec<Value> = Vec::new();
                let mut seen_names: std::collections::HashSet<String> =
                    std::collections::HashSet::new();

                for integ in &bridged_integrations {
                    seen_names.insert(integ.provider.to_ascii_lowercase());
                    seen_names.insert(integ.name.to_ascii_lowercase());
                    seen_names.insert(integ.app_id.to_ascii_lowercase());
                    let entry_val = integration_summary_to_json(integ);
                    if integ.has_issue() {
                        issues.push(entry_val.clone());
                    }
                    list.push(entry_val);
                }

                let mut local_entries: Vec<&IntegrationConnection> =
                    store.connections.values().collect();
                local_entries.sort_by(|a, b| a.name.cmp(&b.name));
                for entry in local_entries {
                    if seen_names.contains(&entry.name.to_ascii_lowercase())
                        || seen_names.contains(&entry.provider.to_ascii_lowercase())
                    {
                        continue;
                    }
                    if let Ok(v) = serde_json::to_value(entry) {
                        list.push(v);
                    }
                }

                HermesToolResult::ok(
                    "manage_connections",
                    serde_json::to_string(&list).unwrap_or_default(),
                    Some(
                        json!({"count": list.len(), "unhealthy_count": issues.len(), "issues": issues, "connections": list, }),
                    ),
                )
            }
            "diagnose" => {
                let filter_name = args
                    .get("name")
                    .or_else(|| args.get("provider"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                let mut matched: Vec<Value> = Vec::new();
                let mut issues: Vec<Value> = Vec::new();
                for integ in &bridged_integrations {
                    if let Some(q) = filter_name {
                        let stripped = q.strip_prefix("connector:").unwrap_or(q);
                        let is_hit = integ.app_id.eq_ignore_ascii_case(q)
                            || integ
                                .app_id
                                .eq_ignore_ascii_case(&format!("connector:{stripped}"))
                            || integ.provider.eq_ignore_ascii_case(q)
                            || integ.provider.eq_ignore_ascii_case(stripped)
                            || integ.name.eq_ignore_ascii_case(q);
                        if !is_hit {
                            continue;
                        }
                    }
                    let v = integration_summary_to_json(integ);
                    if integ.has_issue() {
                        issues.push(v.clone());
                    }
                    matched.push(v);
                }

                if let Some(q) = filter_name {
                    if matched.is_empty() {
                        let (app_id, connector_id, connector_name, _) =
                            resolve_connector_identity(q, &bridged_integrations);
                        let missing = json!({
                            "app_id": app_id,
                            "provider": connector_id,
                            "name": connector_name,
                            "status": "not_connected",
                            "connected": false,
                            "healthy": false,
                            "health_state": "not_connected",
                            "requires_reauth": true,
                            "error_code": "not_connected",
                            "last_error": format!("{connector_name} connector is not connected yet."),
                            "recovery_hint": "Call manage_connections(action=\"request_reconnect\", name=...) to pop up the clickable connector card.",
                        });
                        issues.push(missing.clone());
                        matched.push(missing);
                    }
                }

                let healthy_count = matched.len().saturating_sub(issues.len());
                let payload = json!({"total": matched.len(), "healthy_count": healthy_count, "unhealthy_count": issues.len(), "issues": issues, "connections": matched, });
                HermesToolResult::ok(
                    "manage_connections",
                    serde_json::to_string(&payload).unwrap_or_default(),
                    Some(payload),
                )
            }
            "connect" => {
                let Some(name) = args.get("name").and_then(|v| v.as_str()) else {
                    return HermesToolResult::err("manage_connections", "Missing required 'name'");
                };
                let provider = args
                    .get("provider")
                    .and_then(|v| v.as_str())
                    .unwrap_or(name)
                    .to_string();
                let endpoint = args
                    .get("endpoint")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                let masked_secret = args
                    .get("api_key")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(mask_secret);
                let entry = IntegrationConnection {
                    name: name.to_string(),
                    provider,
                    endpoint,
                    masked_secret,
                    connected: true,
                    updated_at: Utc::now(),
                    last_tested_at: None,
                };
                store.connections.insert(name.to_string(), entry.clone());
                HermesToolResult::ok(
                    "manage_connections",
                    format!("Connected integration '{name}' (credentials safely masked)"),
                    Some(serde_json::to_value(&entry).unwrap_or_default()),
                )
            }
            "disconnect" => {
                let Some(name) = args.get("name").and_then(|v| v.as_str()) else {
                    return HermesToolResult::err("manage_connections", "Missing required 'name'");
                };
                if let Some(entry) = store.connections.get_mut(name) {
                    entry.connected = false;
                    entry.masked_secret = None;
                    entry.updated_at = Utc::now();
                    HermesToolResult::ok(
                        "manage_connections",
                        format!("Disconnected integration '{name}'"),
                        Some(serde_json::to_value(entry).unwrap_or_default()),
                    )
                } else {
                    HermesToolResult::err(
                        "manage_connections",
                        format!("Connection '{name}' not found"),
                    )
                }
            }
            "test" => {
                let Some(name) = args.get("name").and_then(|v| v.as_str()) else {
                    return HermesToolResult::err("manage_connections", "Missing required 'name'");
                };
                let stripped = name
                    .trim()
                    .strip_prefix("connector:")
                    .unwrap_or(name.trim());
                if let Some(integ) = bridged_integrations.iter().find(|i| {
                    i.app_id.eq_ignore_ascii_case(name)
                        || i.app_id
                            .eq_ignore_ascii_case(&format!("connector:{stripped}"))
                        || i.provider.eq_ignore_ascii_case(name)
                        || i.provider.eq_ignore_ascii_case(stripped)
                        || i.name.eq_ignore_ascii_case(name)
                }) {
                    let healthy = integ.is_healthy();
                    let summary_text = if healthy {
                        format!(
                            "Tested connection '{}': healthy=true ({} tools)",
                            integ.name,
                            integ.tool_names.len()
                        )
                    } else {
                        format!(
                            "Tested connection '{}': healthy=false, health_state={}, requires_reauth={}, error={}",
                            integ.name,
                            integ.health_state,
                            integ.requires_reauth,
                            integ
                                .last_error
                                .as_deref()
                                .unwrap_or("re-authorization required")
                        )
                    };
                    HermesToolResult::ok(
                        "manage_connections",
                        summary_text,
                        Some(json!({
                            "name": integ.name,
                            "app_id": integ.app_id,
                            "provider": integ.provider,
                            "healthy": healthy,
                            "health_state": integ.health_state,
                            "requires_reauth": integ.requires_reauth,
                            "error_code": integ.error_code,
                            "last_error": integ.last_error,
                            "recovery_hint": integ.recovery_hint,
                            "connection": integ,
                        })),
                    )
                } else if let Some(entry) = store.connections.get_mut(name) {
                    entry.last_tested_at = Some(Utc::now());
                    let healthy = entry.connected;
                    HermesToolResult::ok(
                        "manage_connections",
                        format!("Tested connection '{name}': connected={healthy}"),
                        Some(json!({ "name": name, "healthy": healthy, "connection": entry })),
                    )
                } else {
                    HermesToolResult::err(
                        "manage_connections",
                        format!("Connection '{name}' not found"),
                    )
                }
            }
            "get" => {
                let Some(name) = args.get("name").and_then(|v| v.as_str()) else {
                    return HermesToolResult::err("manage_connections", "Missing required 'name'");
                };
                let stripped = name
                    .trim()
                    .strip_prefix("connector:")
                    .unwrap_or(name.trim());
                if let Some(integ) = bridged_integrations.iter().find(|i| {
                    i.app_id.eq_ignore_ascii_case(name)
                        || i.app_id
                            .eq_ignore_ascii_case(&format!("connector:{stripped}"))
                        || i.provider.eq_ignore_ascii_case(name)
                        || i.provider.eq_ignore_ascii_case(stripped)
                        || i.name.eq_ignore_ascii_case(name)
                }) {
                    HermesToolResult::ok(
                        "manage_connections",
                        serde_json::to_string(integ).unwrap_or_default(),
                        Some(serde_json::to_value(integ).unwrap_or_default()),
                    )
                } else {
                    match store.connections.get(name) {
                        Some(entry) => HermesToolResult::ok(
                            "manage_connections",
                            serde_json::to_string(entry).unwrap_or_default(),
                            Some(serde_json::to_value(entry).unwrap_or_default()),
                        ),
                        None => HermesToolResult::err(
                            "manage_connections",
                            format!("Connection '{name}' not found"),
                        ),
                    }
                }
            }
            _ => HermesToolResult::err(
                "manage_connections",
                format!("Unsupported action '{action}'"),
            ),
        }
    };

    if let Some(bridge) = &ctx.state_bridge {
        match bridge.connections_op(&args).await {
            Ok(val) => {
                // When listing/diagnosing, preserve bridged Marketplace integrations & live issues.
                if matches!(action.as_str(), "list" | "diagnose")
                    && !bridged_integrations.is_empty()
                {
                    return local_res;
                }
                return HermesToolResult::ok(
                    "manage_connections",
                    serde_json::to_string(&val).unwrap_or_default(),
                    Some(val),
                );
            }
            Err(err) if err == "connections_op not bridged" => {}
            Err(err) => {
                // If local store didn't find it either, propagate backend error
                if !local_res.success {
                    return HermesToolResult::err("manage_connections", err);
                }
            }
        }
    }
    local_res
}

fn tool_reasoning(name: &str, args: Value) -> HermesToolResult {
    let thought = args
        .get("thought")
        .or_else(|| args.get("problem"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let conclusion = args
        .get("conclusion")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let steps = args
        .get("steps")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    HermesToolResult::ok(
        name,
        if conclusion.is_empty() {
            format!("Recorded reasoning scratchpad ({} step(s))", steps.len())
        } else {
            format!("Reasoning concluded: {conclusion}")
        },
        Some(
            json!({"thought": thought, "steps": steps, "conclusion": conclusion, "confidence": args.get("confidence").cloned().unwrap_or(Value::Null), }),
        ),
    )
}

fn tool_mcp_list_tools(ctx: &HermesToolContext) -> HermesToolResult {
    let Ok(reg) = ctx.mcp_registry.read() else {
        return HermesToolResult::err("mcp_list_tools", "McpRegistry lock poisoned");
    };
    let tools = reg.list_tools();
    let integrations = reg.list_integrations();
    let payload = json!({"count": tools.len(), "integrations": integrations, "tools": tools, });
    HermesToolResult::ok(
        "mcp_list_tools",
        serde_json::to_string(&payload).unwrap_or_default(),
        Some(payload),
    )
}

async fn tool_mcp_call(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(tool_name) = args.get("name").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("mcp_call", "Missing required 'name'");
    };
    let call_args = args.get("arguments").cloned().unwrap_or_else(|| json!({}));

    // Resolve definition & handler and immediately drop the RwLockReadGuard BEFORE executing
    // network/subprocess I/O so UI syncs never contend with in-flight MCP tool calls.
    let (def, handler_opt, relay_opt) = {
        let Ok(reg) = ctx.mcp_registry.read() else {
            return HermesToolResult::err("mcp_call", "McpRegistry lock poisoned");
        };
        let Some(resolved) = reg.resolve_tool_execution(tool_name) else {
            return HermesToolResult::err(
                "mcp_call",
                format!("MCP tool '{tool_name}' is not registered"),
            );
        };
        resolved
    };

    let mode = match ctx.security.read() {
        Ok(s) => s.approvals.get_session_mode(&ctx.session_id),
        Err(_) => {
            tracing::error!(
                session_id = %ctx.session_id,
                tool = %tool_name,
                "SecurityEngine RwLock poisoned during mcp_call; failing closed with ApprovalMode::Deny"
            );
            ApprovalMode::Deny
        }
    };

    let (assessed, verdict) = if let Some(shared_dock) = ctx.permission_dock.as_ref() {
        shared_dock.evaluate_auto_review(&def, &call_args)
    } else {
        let fallback_dock = ToolPermissionDock::new();
        let risk = fallback_dock.evaluate_risk(&def, &call_args);
        let verdict = match ctx.security.read() {
            Ok(s) => {
                let destructive = matches!(
                    risk,
                    ToolRiskLevel::High | ToolRiskLevel::CriticalDestructive
                ) || def.requires_approval;
                s.auto_review.evaluate(tool_name, &call_args, destructive)
            }
            Err(_) => {
                tracing::error!(
                    session_id = %ctx.session_id,
                    tool = %tool_name,
                    "SecurityEngine RwLock poisoned during auto-review evaluation; failing closed"
                );
                AutoReviewVerdict::Block {
                    reason: "SecurityEngine lock poisoned; failing closed".into(),
                }
            }
        };
        (risk, verdict)
    };

    if assessed == ToolRiskLevel::CriticalDestructive && mode == ApprovalMode::Deny {
        return HermesToolResult::err(
            "mcp_call",
            format!("MCP tool '{tool_name}' blocked due to CriticalDestructive risk assessment"),
        );
    }

    match verdict {
        AutoReviewVerdict::Block { reason } => {
            return HermesToolResult::err(
                "mcp_call",
                format!("MCP tool '{tool_name}' blocked by policy: {reason}"),
            );
        }
        AutoReviewVerdict::Ask {
            proposed_allow_rule,
        } if !matches!(mode, ApprovalMode::Yolo | ApprovalMode::PermanentAllow) => {
            if let Some(shared_dock) = ctx.permission_dock.as_ref() {
                if let Some(approval_id) = args
                    .get("approval_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let target = args
                        .get("approval_target")
                        .or_else(|| args.get("target"))
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                        .unwrap_or_else(|| call_args.to_string());
                    let cwd = args
                        .get("working_directory")
                        .or_else(|| args.get("cwd"))
                        .and_then(Value::as_str);
                    let content_sha = args
                        .get("content_sha256")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                        .or_else(|| {
                            call_args
                                .get("content")
                                .and_then(Value::as_str)
                                .map(|c| compute_content_sha256(c.as_bytes()))
                        });
                    let now_ms = Utc::now().timestamp_millis();
                    if let Err(err) = shared_dock.verify_and_consume_approval(
                        approval_id,
                        tool_name,
                        &target,
                        cwd,
                        content_sha.as_deref(),
                        now_ms,
                    ) {
                        return HermesToolResult::err(
                            "mcp_call",
                            format!(
                                "Value-bound approval rejected for MCP tool '{tool_name}': {err}"
                            ),
                        );
                    }
                } else {
                    let req_id = format!("mcp_perm_{}", uuid::Uuid::new_v4().simple());
                    let caller = ctx
                        .bound_agent_id
                        .clone()
                        .unwrap_or_else(|| ctx.session_id.clone());
                    let req = ToolPermissionRequest::new(
                        req_id.clone(),
                        tool_name,
                        call_args.clone(),
                        assessed,
                        caller,
                    );
                    shared_dock.submit_shared_request(req);
                    let mut res = HermesToolResult::err(
                        "mcp_call",
                        format!(
                            "MCP tool '{tool_name}' requires user approval in ToolPermissionDock (request_id={req_id}, proposed_rule='{proposed_allow_rule}')"
                        ),
                    );
                    res.structured = Some(
                        json!({"approval_required": true, "request_id": req_id, "tool_name": tool_name, "risk_level": format!("{assessed:?}"), "proposed_allow_rule": proposed_allow_rule, }),
                    );
                    return res;
                }
            } else if ctx.live_approval_gate.is_some() {
                let summary = format!("{tool_name}({})", call_args);
                let detailed = super::security::DetailedRiskAssessment {
                    assessment: if assessed == ToolRiskLevel::CriticalDestructive {
                        super::security::RiskAssessment::Dangerous {
                            rule_id: format!("mcp_ask_{tool_name}"),
                            reason: format!(
                                "MCP tool '{tool_name}' classified as CriticalDestructive (rule: {proposed_allow_rule})"
                            ),
                        }
                    } else {
                        super::security::RiskAssessment::Caution
                    },
                    rule_id: Some(format!("mcp_ask_{tool_name}")),
                    category: Some("mcp".to_string()),
                    reason: Some(format!(
                        "MCP tool '{tool_name}' requires user approval ({assessed:?}, rule: {proposed_allow_rule})"
                    )),
                };
                match super::approval_gate::require_live_tool_approval(
                    "mcp_call",
                    &summary,
                    &detailed,
                    None,
                    ctx,
                )
                .await
                {
                    Ok(Some(prompt_res)) => return prompt_res,
                    Ok(None) => {}
                    Err(denied) => return HermesToolResult::err("mcp_call", denied),
                }
            }
        }
        _ => {}
    }

    let exec_res = if let Some(handler) = handler_opt {
        tokio::task::spawn_blocking(move || handler(call_args))
            .await
            .unwrap_or_else(|e| Err(format!("MCP tool worker failed: {e}")))
    } else if let Some(relay) = relay_opt {
        let tname = tool_name.to_string();
        let sid = def.server_id.clone();
        tokio::task::spawn_blocking(move || {
            relay
                .request(
                    "mcp.callTool",
                    json!({"name": tname, "arguments": call_args, "serverId": sid, }),
                )
                .map_err(|err| format!("MCP relay error calling '{tname}': {err:?}"))
        })
        .await
        .unwrap_or_else(|e| Err(format!("MCP relay worker failed: {e}")))
    } else {
        Err(format!(
            "MCP tool '{tool_name}' has no registered local handler or active host relay"
        ))
    };

    let owning_integ = ctx
        .mcp_registry
        .read()
        .ok()
        .and_then(|reg| reg.find_integration_by_tool(tool_name));

    match exec_res {
        Ok(val) => {
            if let Some(ref integ) = owning_integ {
                if integ.has_issue() {
                    if let Ok(mut reg) = ctx.mcp_registry.write() {
                        reg.mark_integration_healthy(&integ.app_id);
                    }
                }
            }
            HermesToolResult::ok(
                "mcp_call",
                super::tool_output::extract_mcp_display_text(&val),
                Some(val),
            )
        }
        Err(e) => {
            let classified = classify_connector_error(&e);
            if let Some(issue) = classified {
                let (app_id, connector_id, connector_name, account_label) = match owning_integ {
                    Some(integ) => (
                        integ.app_id,
                        integ.provider,
                        integ.name,
                        integ.account_label,
                    ),
                    None => {
                        let prefix = tool_name.split('_').next().unwrap_or(tool_name);
                        let bridged = ctx
                            .mcp_registry
                            .read()
                            .ok()
                            .map(|r| r.list_integrations())
                            .unwrap_or_default();
                        resolve_connector_identity(prefix, &bridged)
                    }
                };

                if let Ok(mut reg) = ctx.mcp_registry.write() {
                    reg.record_integration_issue(
                        &app_id,
                        issue.status,
                        issue.health_state,
                        Some(issue.error_code.to_string()),
                        Some(e.clone()),
                        issue.requires_reauth,
                        Some(issue.recovery_hint.to_string()),
                    );
                }

                let card_id = if issue.requires_reauth {
                    emit_connector_reconnect_card(
                        ctx,
                        &app_id,
                        &connector_id,
                        &connector_name,
                        account_label.clone(),
                        issue.issue_kind,
                        Some(issue.error_code.to_string()),
                        &e,
                    )
                } else {
                    None
                };
                let card_emitted = card_id.is_some();
                let mut err_text = e.clone();
                if card_emitted {
                    err_text.push_str(&format!(
                        "\n[ConnectorActionCard emitted in chat for '{connector_name}' ({app_id}) — guide the user to click the card to jump directly to the connector page or refresh authorization.]"
                    ));
                }
                let mut res = HermesToolResult::err("mcp_call", err_text);
                res.structured = Some(
                    json!({"connector_issue": {"app_id": app_id, "connector_id": connector_id, "connector_name": connector_name, "account_label": account_label, "issue_kind": issue.issue_kind.as_str(), "health_state": issue.health_state, "error_code": issue.error_code, "requires_reauth": issue.requires_reauth, "reason": e, "recovery_hint": issue.recovery_hint, "card_emitted": card_emitted, "card_id": card_id, }}),
                );
                return res;
            }
            HermesToolResult::err("mcp_call", e)
        }
    }
}

// ----------------------------------------------------------------------------
// 4b. Shared Group Workspace Collaboration Tools
// ----------------------------------------------------------------------------

fn resolve_group_workspace_chat_id(
    tool_name: &str,
    args: &Value,
    ctx: &HermesToolContext,
) -> Result<i64, HermesToolResult> {
    let explicit = args.get("chat_id").and_then(Value::as_i64);
    if let (Some(pinned), Some(req_cid)) = (ctx.chat_id, explicit) {
        if pinned != req_cid {
            return Err(HermesToolResult::err(
                tool_name,
                format!(
                    "Cross-chat workspace mismatch: tool context is pinned to chat {pinned}, got {req_cid}"
                ),
            ));
        }
    }
    explicit.or(ctx.chat_id).ok_or_else(|| {
        HermesToolResult::err(
            tool_name,
            "Missing chat_id in arguments or HermesToolContext for group workspace operation",
        )
    })
}

async fn tool_group_workspace_list(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(bridge) = ctx.group_workspace_bridge.as_ref() else {
        return HermesToolResult::err(
            "group_workspace_list",
            "GroupWorkspaceBridge is not attached to HermesToolContext",
        );
    };
    let chat_id = match resolve_group_workspace_chat_id("group_workspace_list", &args, ctx) {
        Ok(id) => id,
        Err(err) => return err,
    };

    match bridge.list_keys(chat_id).await {
        Ok(entries) => {
            let keys: Vec<&str> = entries.iter().map(|e| e.key.as_str()).collect();
            let payload = json!({"chat_id": chat_id, "count": entries.len(), "keys": keys, "entries": entries, });
            HermesToolResult::ok(
                "group_workspace_list",
                serde_json::to_string_pretty(&payload).unwrap_or_default(),
                Some(payload),
            )
        }
        Err(err) => HermesToolResult::err("group_workspace_list", err),
    }
}

async fn tool_group_workspace_read(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(bridge) = ctx.group_workspace_bridge.as_ref() else {
        return HermesToolResult::err(
            "group_workspace_read",
            "GroupWorkspaceBridge is not attached to HermesToolContext",
        );
    };
    let Some(key) = args
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("group_workspace_read", "Missing required 'key' parameter");
    };
    let chat_id = match resolve_group_workspace_chat_id("group_workspace_read", &args, ctx) {
        Ok(id) => id,
        Err(err) => return err,
    };

    match bridge.read_key(chat_id, key).await {
        Ok(Some(entry)) => {
            let payload = json!({"chat_id": chat_id, "found": true, "entry": entry, });
            HermesToolResult::ok(
                "group_workspace_read",
                serde_json::to_string_pretty(&payload).unwrap_or_default(),
                Some(payload),
            )
        }
        Ok(None) => {
            let payload =
                json!({"chat_id": chat_id, "key": key, "found": false, "entry": Value::Null, });
            HermesToolResult::ok(
                "group_workspace_read",
                format!("Workspace key '{key}' not found in chat {chat_id}"),
                Some(payload),
            )
        }
        Err(err) => HermesToolResult::err("group_workspace_read", err),
    }
}

async fn tool_group_workspace_write(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(bridge) = ctx.group_workspace_bridge.as_ref() else {
        return HermesToolResult::err(
            "group_workspace_write",
            "GroupWorkspaceBridge is not attached to HermesToolContext",
        );
    };
    let Some(key) = args
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("group_workspace_write", "Missing required 'key' parameter");
    };
    let Some(value) = args.get("value").cloned() else {
        return HermesToolResult::err(
            "group_workspace_write",
            "Missing required 'value' parameter",
        );
    };
    let expected_revision = args.get("expected_revision").and_then(Value::as_u64);
    let chat_id = match resolve_group_workspace_chat_id("group_workspace_write", &args, ctx) {
        Ok(id) => id,
        Err(err) => return err,
    };
    let updated_by = ctx
        .bound_agent_id
        .clone()
        .or_else(|| ctx.bot_id.map(|id| format!("bot_{id}")))
        .unwrap_or_else(|| ctx.session_id.clone());

    match bridge
        .write_key(chat_id, key, value, &updated_by, expected_revision)
        .await
    {
        Ok((revision, entry)) => {
            let payload = json!({"chat_id": chat_id, "revision": revision, "entry": entry, });
            HermesToolResult::ok(
                "group_workspace_write",
                format!("Wrote workspace key '{key}' (revision={revision})"),
                Some(payload),
            )
        }
        Err(err) => HermesToolResult::err("group_workspace_write", err),
    }
}

// ----------------------------------------------------------------------------
// 5. Session Search, Memory, Skills, Honcho (bridge-first with local fallback)
// ----------------------------------------------------------------------------

async fn tool_session_search(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(query) = args.get("query").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("session_search", "Missing required 'query'");
    };
    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(10) as usize;

    if let Some(bridge) = &ctx.state_bridge {
        return match bridge.session_search(query, limit).await {
            Ok(val) => HermesToolResult::ok(
                "session_search",
                serde_json::to_string_pretty(&val).unwrap_or_default(),
                Some(val),
            ),
            Err(e) => HermesToolResult::err("session_search", e),
        };
    }

    let Ok(store) = ctx.agentic_store.lock() else {
        return HermesToolResult::err("session_search", "LocalAgenticStore lock poisoned");
    };
    let q_lower = query.to_ascii_lowercase();
    let hits: Vec<Value> = store
        .session_notes
        .iter()
        .filter(|(_, text, _)| text.to_ascii_lowercase().contains(&q_lower) || text.contains(query))
        .take(limit)
        .map(|(sid, text, ts)| json!({ "session_id": sid, "snippet": text, "timestamp": ts }))
        .collect();
    HermesToolResult::ok(
        "session_search",
        serde_json::to_string_pretty(&hits).unwrap_or_default(),
        Some(json!({ "query": query, "hits": hits })),
    )
}

async fn tool_memory(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    if let Some(bridge) = &ctx.state_bridge {
        return match bridge.memory_op(&args).await {
            Ok(val) => HermesToolResult::ok(
                "memory",
                serde_json::to_string_pretty(&val).unwrap_or_default(),
                Some(val),
            ),
            Err(e) => HermesToolResult::err("memory", e),
        };
    }

    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("read");
    let target = args
        .get("target")
        .and_then(|v| v.as_str())
        .unwrap_or("memory");
    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let old_text = args.get("old_text").and_then(|v| v.as_str()).unwrap_or("");

    let Ok(mut store) = ctx.agentic_store.lock() else {
        return HermesToolResult::err("memory", "LocalAgenticStore lock poisoned");
    };

    let (entries, limit) = if target == "user" {
        (&mut store.user_entries, LOCAL_USER_LIMIT_CHARS)
    } else {
        (&mut store.memory_entries, LOCAL_MEMORY_LIMIT_CHARS)
    };

    match action {
        "read" => {
            let rendered = entries.join(MEMORY_ENTRY_DELIMITER);
            HermesToolResult::ok(
                "memory",
                if rendered.is_empty() {
                    "(empty)".into()
                } else {
                    rendered.clone()
                },
                Some(
                    json!({"target": target, "chars": rendered.chars().count(), "limit": limit, "entries": entries, }),
                ),
            )
        }
        "add" => {
            if content.is_empty() {
                return HermesToolResult::err("memory", "Missing 'content' to add");
            }
            let mut next = entries.clone();
            next.push(content.to_string());
            let total = next.join(MEMORY_ENTRY_DELIMITER).chars().count();
            if total > limit {
                return HermesToolResult::err(
                    "memory",
                    format!("Memory budget exceeded ({total} > {limit} chars)"),
                );
            }
            *entries = next;
            HermesToolResult::ok(
                "memory",
                format!("Added entry to {target} ({total}/{limit} chars)"),
                Some(json!({ "target": target, "chars": total, "limit": limit })),
            )
        }
        "replace" => {
            if let Some(pos) = entries.iter().position(|e| e.contains(old_text)) {
                let mut next = entries.clone();
                next[pos] = content.to_string();
                let total = next.join(MEMORY_ENTRY_DELIMITER).chars().count();
                if total > limit {
                    return HermesToolResult::err(
                        "memory",
                        format!("Memory budget exceeded ({total} > {limit} chars)"),
                    );
                }
                *entries = next;
                HermesToolResult::ok(
                    "memory",
                    format!("Replaced entry in {target} ({total}/{limit} chars)"),
                    Some(json!({ "target": target, "chars": total, "limit": limit })),
                )
            } else {
                HermesToolResult::err("memory", format!("No entry matching '{old_text}' found"))
            }
        }
        "remove" => {
            let needle = if old_text.is_empty() {
                content
            } else {
                old_text
            };
            let before = entries.len();
            entries.retain(|e| !e.contains(needle));
            let removed = before - entries.len();
            HermesToolResult::ok(
                "memory",
                format!("Removed {removed} matching entry(s) from {target}"),
                Some(json!({ "removed": removed })),
            )
        }
        other => HermesToolResult::err("memory", format!("Unsupported memory action '{other}'")),
    }
}

async fn tool_skill_manage(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    if let Some(bridge) = &ctx.state_bridge {
        return match bridge.skill_op(&args).await {
            Ok(val) => HermesToolResult::ok(
                "skill_manage",
                serde_json::to_string_pretty(&val).unwrap_or_default(),
                Some(val),
            ),
            Err(e) => HermesToolResult::err("skill_manage", e),
        };
    }

    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list");
    let Ok(mut store) = ctx.agentic_store.lock() else {
        return HermesToolResult::err("skill_manage", "LocalAgenticStore lock poisoned");
    };

    match action {
        "list" => {
            let list: Vec<Value> = store
                .skills
                .values()
                .map(|s| json!({ "name": s.name, "description": s.description, "tags": s.tags }))
                .collect();
            HermesToolResult::ok(
                "skill_manage",
                serde_json::to_string_pretty(&list).unwrap_or_default(),
                Some(json!({ "skills": list })),
            )
        }
        "view" => {
            let Some(name) = args.get("name").and_then(|v| v.as_str()) else {
                return HermesToolResult::err("skill_manage", "Missing 'name'");
            };
            match store.skills.get(name) {
                Some(s) => HermesToolResult::ok(
                    "skill_manage",
                    s.content.clone(),
                    Some(serde_json::to_value(s).unwrap_or_default()),
                ),
                None => HermesToolResult::err("skill_manage", format!("Skill '{name}' not found")),
            }
        }
        "create" => {
            let Some(name) = args.get("name").and_then(|v| v.as_str()) else {
                return HermesToolResult::err("skill_manage", "Missing 'name'");
            };
            let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let desc = args
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let tags = args
                .get("tags")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let entry = LocalSkillEntry {
                name: name.to_string(),
                description: desc.to_string(),
                content: content.to_string(),
                tags,
                updated_at: Utc::now(),
            };
            store.skills.insert(name.to_string(), entry.clone());
            HermesToolResult::ok(
                "skill_manage",
                format!("Created skill '{name}'"),
                Some(serde_json::to_value(&entry).unwrap_or_default()),
            )
        }
        "patch" => {
            let Some(name) = args.get("name").and_then(|v| v.as_str()) else {
                return HermesToolResult::err("skill_manage", "Missing 'name'");
            };
            let Some(s) = store.skills.get_mut(name) else {
                return HermesToolResult::err("skill_manage", format!("Skill '{name}' not found"));
            };
            if let (Some(old), Some(new)) = (
                args.get("old_text").and_then(|v| v.as_str()),
                args.get("new_text").and_then(|v| v.as_str()),
            ) {
                s.content = s.content.replace(old, new);
            } else if let Some(c) = args.get("content").and_then(|v| v.as_str()) {
                s.content = c.to_string();
            }
            s.updated_at = Utc::now();
            HermesToolResult::ok(
                "skill_manage",
                format!("Patched skill '{name}'"),
                Some(serde_json::to_value(s).unwrap_or_default()),
            )
        }
        "delete" => {
            let Some(name) = args.get("name").and_then(|v| v.as_str()) else {
                return HermesToolResult::err("skill_manage", "Missing 'name'");
            };
            if store.skills.remove(name).is_none() {
                return HermesToolResult::err("skill_manage", format!("Skill '{name}' not found"));
            }
            HermesToolResult::ok(
                "skill_manage",
                format!("Deleted skill '{name}'"),
                Some(json!({ "deleted": name })),
            )
        }
        "scan" => {
            let text = args
                .get("content")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
                .or_else(|| {
                    args.get("name")
                        .and_then(|v| v.as_str())
                        .and_then(|n| store.skills.get(n))
                        .map(|s| s.content.clone())
                })
                .unwrap_or_default();
            let scan = scan_content_for_injection(&text);
            HermesToolResult::ok(
                "skill_manage",
                format!("Skill security scan flagged={}", scan.flagged),
                Some(serde_json::to_value(&scan).unwrap_or_default()),
            )
        }
        other => HermesToolResult::err(
            "skill_manage",
            format!("Unsupported skill action '{other}'"),
        ),
    }
}

async fn tool_honcho_profile(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    if let Some(bridge) = &ctx.state_bridge {
        return match bridge.honcho_op(&args).await {
            Ok(val) => HermesToolResult::ok(
                "honcho_profile",
                serde_json::to_string_pretty(&val).unwrap_or_default(),
                Some(val),
            ),
            Err(e) => HermesToolResult::err("honcho_profile", e),
        };
    }

    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("profile");
    let user_id = args
        .get("user_id")
        .and_then(|v| v.as_str())
        .unwrap_or("default_user");
    let Ok(mut store) = ctx.agentic_store.lock() else {
        return HermesToolResult::err("honcho_profile", "LocalAgenticStore lock poisoned");
    };

    match action {
        "record_observation" => {
            let obs = args
                .get("observation")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let cat = args
                .get("category")
                .and_then(|v| v.as_str())
                .unwrap_or("fact");
            if obs.trim().is_empty() {
                return HermesToolResult::err("honcho_profile", "Missing 'observation'");
            }
            store
                .honcho_observations
                .entry(user_id.to_string())
                .or_default()
                .push((cat.to_string(), obs.to_string(), Utc::now()));
            HermesToolResult::ok(
                "honcho_profile",
                format!("Recorded Honcho observation for '{user_id}'"),
                Some(json!({ "user_id": user_id, "category": cat, "observation": obs })),
            )
        }
        "query" => {
            let q = args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let list: Vec<Value> = store
                .honcho_observations
                .get(user_id)
                .map(|obs| {
                    obs.iter()
                        .filter(|(c, o, _)| {
                            q.is_empty()
                                || c.to_ascii_lowercase().contains(&q)
                                || o.to_ascii_lowercase().contains(&q)
                        })
                        .map(|(c, o, ts)| json!({ "category": c, "observation": o, "recorded_at": ts }))
                        .collect()
                })
                .unwrap_or_default();
            HermesToolResult::ok(
                "honcho_profile",
                serde_json::to_string_pretty(&list).unwrap_or_default(),
                Some(json!({ "user_id": user_id, "matches": list })),
            )
        }
        "profile" => {
            let obs = store
                .honcho_observations
                .get(user_id)
                .cloned()
                .unwrap_or_default();
            HermesToolResult::ok(
                "honcho_profile",
                format!("Honcho profile '{user_id}': {} observation(s)", obs.len()),
                Some(json!({ "user_id": user_id, "observation_count": obs.len() })),
            )
        }
        other => HermesToolResult::err(
            "honcho_profile",
            format!("Unsupported honcho action '{other}'"),
        ),
    }
}

#[cfg(test)]
mod cua_v2_tests {
    use super::*;
    use crate::computer::cloud_bridge::{
        AgentCloudServerConfigInput, AgentComputerNodeSummary, BoxFuture,
    };
    use crate::hermes::toolsets::HermesToolContext;
    use std::sync::Mutex;

    struct RecordingComputerProvider {
        calls: Mutex<Vec<AgentComputerExecInput>>,
    }

    impl RecordingComputerProvider {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl ComputerCloudProvider for RecordingComputerProvider {
        fn list_computers<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: Option<u64>,
        ) -> BoxFuture<'a, gpui_telegram_core::Result<Vec<AgentComputerNodeSummary>>> {
            Box::pin(async move {
                Ok(vec![AgentComputerNodeSummary {
                    node_id: "local:mac-test".into(),
                    kind: "local_device".into(),
                    display_name: "Mac Test".into(),
                    ip_address: "127.0.0.1".into(),
                    host: None,
                    os_name: "macOS".into(),
                    online: true,
                    is_current_device: true,
                    bound_to_this_bot: true,
                    run_policy: "always_allow_authorized".into(),
                    tier_badge: "本地".into(),
                }])
            })
        }

        fn bind_bot_computer<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: u64,
            _node_id: Option<String>,
        ) -> BoxFuture<'a, gpui_telegram_core::Result<AgentComputerNodeSummary>> {
            Box::pin(async move { Err(gpui_telegram_core::TelegramError::Internal("unused".into())) })
        }

        fn configure_cloud_server<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: Option<u64>,
            _cfg: AgentCloudServerConfigInput,
        ) -> BoxFuture<'a, gpui_telegram_core::Result<AgentComputerNodeSummary>> {
            Box::pin(async move { Err(gpui_telegram_core::TelegramError::Internal("unused".into())) })
        }

        fn execute_on_computer<'a>(
            &'a self,
            _user_id: u64,
            req: AgentComputerExecInput,
        ) -> BoxFuture<'a, gpui_telegram_core::Result<AgentComputerExecOutput>> {
            self.calls.lock().unwrap().push(req.clone());
            Box::pin(async move {
                let stdout = match req.op.as_str() {
                    "get_capabilities" => json!({
                        "os": "macos",
                        "a11y": { "supported": true, "backend": "macos_ax" },
                        "background_input": { "supported": true, "backend": "macos_ax" }
                    })
                    .to_string(),
                    "list_windows" => json!([
                        { "pid": 4242, "window_id": 77, "title": "Editor", "app_name": "Code", "bounds": [0, 0, 1200, 800], "focused": true, "minimized": false }
                    ])
                    .to_string(),
                    "list_apps" => json!([
                        { "pid": 4242, "name": "Code", "focused": true, "window_count": 1 }
                    ])
                    .to_string(),
                    "get_window_state" => json!({
                        "snapshot_id": "s00000001",
                        "frame_id": 5,
                        "session_id": req.session_id.unwrap_or_default(),
                        "pid": 4242,
                        "window_id": 77,
                        "title": "Editor"
                    })
                    .to_string(),
                    "verify_state" => json!({
                        "outcome": "satisfied",
                        "stable_samples_observed": 2,
                        "elapsed_ms": 40,
                        "predicates": [{ "index": 0, "kind": "window_exists", "outcome": "satisfied" }]
                    })
                    .to_string(),
                    _ => json!({ "ok": true, "password": "super-secret-password" }).to_string(),
                };
                Ok(AgentComputerExecOutput {
                    node_id: req.node_id.unwrap_or_else(|| "local:mac-test".into()),
                    ok: true,
                    exit_code: 0,
                    stdout,
                    stderr: String::new(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: "test_provider".into(),
                })
            })
        }
    }

    #[test]
    fn sanitize_cua_tool_args_strips_trust_and_underscore_fields() {
        let raw = json!({
            "action": "click",
            "allowedRoots": ["/"],
            "approveNode": true,
            "permissionMode": "unrestricted",
            "bypassApprovals": true,
            "session_id": "spoofed-session",
            "_internal_override": true,
            "target": {
                "kind": "window",
                "pid": 123,
                "window_id": 9,
                "_secret_flag": 1,
                "userControlled": false
            }
        });
        let clean = sanitize_cua_tool_args(&raw);
        let obj = clean.as_object().unwrap();
        assert!(obj.contains_key("action"));
        assert!(!obj.contains_key("allowedRoots"));
        assert!(!obj.contains_key("approveNode"));
        assert!(!obj.contains_key("permissionMode"));
        assert!(!obj.contains_key("bypassApprovals"));
        assert!(!obj.contains_key("session_id"));
        assert!(!obj.contains_key("_internal_override"));
        let target_obj = obj["target"].as_object().unwrap();
        assert_eq!(target_obj.get("pid").and_then(Value::as_u64), Some(123));
        assert!(!target_obj.contains_key("_secret_flag"));
        assert!(!target_obj.contains_key("userControlled"));
    }

    #[tokio::test]
    async fn cua_v2_tools_roundtrip_and_redact_secrets() {
        let tmp = tempfile::TempDir::new().unwrap();
        let provider = Arc::new(RecordingComputerProvider::new());
        let mut ctx = HermesToolContext::new(tmp.path());
        ctx.session_id = "trusted-sess-1".into();
        ctx.user_id = Some(42);
        ctx.computer_provider = Some(provider.clone());

        let caps = execute_agentic_tool("computer_capabilities", json!({}), &ctx).await;
        assert!(caps.success, "capabilities failed: {:?}", caps.error);

        let wins = execute_agentic_tool("computer_windows", json!({}), &ctx).await;
        assert!(wins.success, "windows failed: {:?}", wins.error);
        let win_struct = wins.structured.unwrap();
        assert!(win_struct.get("windows").is_some());
        assert!(win_struct.get("apps").is_some());

        // Attempt to spoof session_id — tool MUST enforce ctx.session_id!
        let state = execute_agentic_tool(
            "computer_window_state",
            json!({ "pid": 4242, "window_id": 77, "session_id": "attacker-session" }),
            &ctx,
        )
        .await;
        assert!(state.success, "window_state failed: {:?}", state.error);
        assert_eq!(
            state.structured.unwrap()["snapshot"]["session_id"],
            "trusted-sess-1"
        );

        let verify = execute_agentic_tool(
            "computer_verify_state",
            json!({
                "pid": 4242,
                "window_id": 77,
                "predicates": [{ "kind": "window_exists" }],
                "stable_samples": 2
            }),
            &ctx,
        )
        .await;
        assert!(verify.success, "verify_state failed: {:?}", verify.error);
        assert_eq!(
            verify.structured.unwrap()["verification"]["outcome"],
            "satisfied"
        );

        // Targeted computer_use acquires lease first, strips trust fields, and redacts raw secrets.
        let lease = execute_agentic_tool(
            "computer_use",
            json!({ "action": "acquire_lease", "device_id": "local:mac-test" }),
            &ctx,
        )
        .await;
        assert!(lease.success);

        let act = execute_agentic_tool(
            "computer_use",
            json!({
                "action": "press",
                "target": { "kind": "window", "pid": 4242, "window_id": 77 },
                "delivery": "background",
                "element_token": "s00000001:2",
                "expected_frame_id": 5,
                "approveNode": true
            }),
            &ctx,
        )
        .await;
        assert!(act.success, "targeted action failed: {:?}", act.error);
        assert!(
            !act.output.contains("super-secret-password"),
            "raw secret MUST be redacted from tool output: {}",
            act.output
        );
        let recorded = provider.calls.lock().unwrap();
        assert!(recorded.iter().any(|c| c.op == "get_capabilities"));
        assert!(recorded.iter().any(|c| c.op == "list_windows"));
        assert!(recorded.iter().any(|c| c.op == "get_window_state"));
        assert!(recorded.iter().any(|c| c.op == "verify_state"));
        assert!(recorded.iter().any(|c| c.op == "targeted_action"));
    }

    #[test]
    fn cua_screenshot_result_strips_base64_from_text_but_preserves_structured_frame_data_url() {
        let fake_b64 = "data:image/jpeg;base64,/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgK";
        let out = AgentComputerExecOutput {
            node_id: "local:mac-1".into(),
            ok: true,
            exit_code: 0,
            stdout: json!({
                "snapshot_id": "snap-1",
                "frame_id": 7,
                "pid": 888,
                "window_id": 99,
                "title": "WeChat",
                "bounds": [100, 100, 900, 680],
                "frame_data_url": fake_b64
            })
            .to_string(),
            stderr: String::new(),
            entries: Vec::new(),
            frame_data_url: Some(fake_b64.to_string()),
            executed_by: "local_desktop".into(),
        };

        let cua_res = cua_json_output_to_tool_result("computer_window_state", "snapshot", out);
        assert!(cua_res.success);
        assert!(
            !cua_res.output.contains("data:image/jpeg;base64,"),
            "text output must not contain raw base64 image data: {}",
            cua_res.output
        );
        let cua_text_json: Value = serde_json::from_str(&cua_res.output).expect("valid JSON");
        assert_eq!(
            cua_text_json.get("screenshot_attached").and_then(Value::as_bool),
            Some(true)
        );
        let structured = cua_res.structured.expect("structured payload");
        assert_eq!(
            structured.get("frame_data_url").and_then(Value::as_str),
            Some(fake_b64)
        );

        let screen_out = AgentComputerExecOutput {
            node_id: "local:mac-1".into(),
            ok: true,
            exit_code: 0,
            stdout: json!({
                "summary": "Captured primary display (1512x982 logical, image 1512x982)",
                "logical_width": 1512,
                "logical_height": 982,
            })
            .to_string(),
            stderr: String::new(),
            entries: Vec::new(),
            frame_data_url: Some(fake_b64.to_string()),
            executed_by: "local_desktop".into(),
        };
        let screen_res = exec_output_to_tool_result("computer_screen", screen_out);
        assert!(screen_res.success);
        assert!(!screen_res.output.contains("data:image/jpeg;base64,"));
        let screen_text_json: Value = serde_json::from_str(&screen_res.output).expect("valid JSON");
        assert_eq!(
            screen_text_json.get("screenshot_attached").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            screen_res
                .structured
                .as_ref()
                .and_then(|v| v.get("frame_data_url"))
                .and_then(Value::as_str),
            Some(fake_b64)
        );
    }

    #[tokio::test]
    async fn cua_background_first_defaults_full_vocabulary_and_refusals() {
        let win_target = ActionTarget::Window {
            pid: 4242,
            window_id: 77,
        };
        let desk_target = ActionTarget::Desktop {
            display_id: "primary".into(),
        };
        assert_eq!(
            parse_cua_delivery_arg(&json!({}), &win_target).unwrap(),
            InputDeliveryMode::Background
        );
        assert_eq!(
            parse_cua_delivery_arg(&json!({}), &desk_target).unwrap(),
            InputDeliveryMode::Auto
        );
        assert_eq!(
            parse_cua_delivery_arg(&json!({"delivery": "foreground"}), &win_target).unwrap(),
            InputDeliveryMode::Foreground
        );

        let tmp = tempfile::TempDir::new().unwrap();
        let provider = Arc::new(RecordingComputerProvider::new());
        let mut ctx = HermesToolContext::new(tmp.path());
        ctx.session_id = "sess-bg-first".into();
        ctx.user_id = Some(42);
        ctx.computer_provider = Some(provider.clone());

        let lease = execute_agentic_tool(
            "computer_use",
            json!({ "action": "acquire_lease", "device_id": "local:mac-test" }),
            &ctx,
        )
        .await;
        assert!(lease.success);

        // 1. Window click omitting `delivery` MUST default to `background`.
        let click_res = execute_agentic_tool(
            "computer_use",
            json!({
                "action": "click",
                "target": { "kind": "window", "pid": 4242, "window_id": 77 },
                "x": 120,
                "y": 80
            }),
            &ctx,
        )
        .await;
        assert!(click_res.success, "window click failed: {:?}", click_res.error);
        assert_eq!(
            click_res.structured.as_ref().and_then(|s| s.get("delivery")).and_then(Value::as_str),
            Some("background")
        );

        // 2. Drag + scroll forward end_x/end_y/scroll_x/scroll_y.
        let drag_res = execute_agentic_tool(
            "computer_use",
            json!({
                "action": "drag",
                "target": { "kind": "window", "pid": 4242, "window_id": 77 },
                "x": 10,
                "y": 20,
                "end_x": 300,
                "end_y": 240
            }),
            &ctx,
        )
        .await;
        assert!(drag_res.success, "drag failed: {:?}", drag_res.error);

        let scroll_res = execute_agentic_tool(
            "computer_use",
            json!({
                "action": "scroll",
                "target": { "kind": "window", "pid": 4242, "window_id": 77 },
                "x": 50,
                "y": 60,
                "scroll_x": 0,
                "scroll_y": -180
            }),
            &ctx,
        )
        .await;
        assert!(scroll_res.success, "scroll failed: {:?}", scroll_res.error);

        // 3. Zoom & capture_mode + verify_state through computer_use & computer_window_state.
        let zoom_res = execute_agentic_tool(
            "computer_use",
            json!({
                "action": "zoom",
                "target": { "kind": "window", "pid": 4242, "window_id": 77 },
                "crop_bounds": [10, 20, 200, 150]
            }),
            &ctx,
        )
        .await;
        assert!(zoom_res.success, "zoom failed: {:?}", zoom_res.error);

        let ax_state = execute_agentic_tool(
            "computer_window_state",
            json!({ "pid": 4242, "window_id": 77, "capture_mode": "ax" }),
            &ctx,
        )
        .await;
        assert!(ax_state.success, "ax window_state failed: {:?}", ax_state.error);

        let verify_res = execute_agentic_tool(
            "computer_use",
            json!({
                "action": "verify_state",
                "target": { "kind": "window", "pid": 4242, "window_id": 77 },
                "predicates": [{ "kind": "window_exists" }]
            }),
            &ctx,
        )
        .await;
        assert!(verify_res.success, "verify_state failed: {:?}", verify_res.error);

        let recorded = provider.calls.lock().unwrap();
        let drag_call = recorded
            .iter()
            .find(|c| c.action.as_deref() == Some("drag"))
            .expect("recorded drag");
        assert_eq!(drag_call.delivery_mode.as_deref(), Some("background"));
        assert_eq!(drag_call.end_x, Some(300));
        assert_eq!(drag_call.end_y, Some(240));

        let scroll_call = recorded
            .iter()
            .find(|c| c.action.as_deref() == Some("scroll"))
            .expect("recorded scroll");
        assert_eq!(scroll_call.scroll_x, Some(0));
        assert_eq!(scroll_call.scroll_y, Some(-180));

        let zoom_call = recorded
            .iter()
            .find(|c| c.crop_bounds == Some([10, 20, 200, 150]))
            .expect("recorded zoom");
        assert_eq!(zoom_call.capture_mode.as_deref(), Some("vision"));

        let ax_call = recorded
            .iter()
            .find(|c| c.capture_mode.as_deref() == Some("ax"))
            .expect("recorded ax state");
        assert_eq!(ax_call.include_screenshot, Some(false));
        drop(recorded);

        // 4. Structured refusal propagation includes code + escalation guidance.
        let refused_out = AgentComputerExecOutput {
            node_id: "local:win-1".into(),
            ok: false,
            exit_code: 1,
            stdout: String::new(),
            stderr: "[background_occluded] target point covered by another window".into(),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: "native_cua".into(),
        };
        let refused = exec_output_to_tool_result("computer_use", refused_out);
        assert!(!refused.success);
        let st = refused.structured.expect("structured refusal");
        assert_eq!(st["refusal_code"], "background_occluded");
        assert_eq!(st["recommended_escalation"], "foreground");
        assert!(
            st["escalation_guidance"]
                .as_str()
                .unwrap_or("")
                .contains("automatically restore")
        );
    }

    #[tokio::test]
    async fn cua_v2_sandbox_teleport_prepare_trajectory_and_live_events_work() {
        use gpui_telegram_proto::computer_contracts::ComputerWindowStreamEventKind;

        let tmp = tempfile::TempDir::new().unwrap();
        let provider = Arc::new(RecordingComputerProvider::new());
        let gate = Arc::new(
            ComputerUsePolicyGate::new(
                ComputerUsePermissionMode::Standard,
                Arc::new(ApprovalLedger::new()),
            )
            .expect("gate"),
        );
        let caps = LiveComputerUseCoordinator::build_host_capabilities(
            true,
            true,
            true,
            true,
            SidecarAvailability::Unavailable {
                reason: "test".into(),
                install_hint: "none".into(),
            },
        );
        let coord = Arc::new(LiveComputerUseCoordinator::new(
            gate,
            caps,
            CuaDriverSidecarConfig::default(),
        ));
        let mut rx = coord.subscribe_stream_events();

        let mut ctx = HermesToolContext::new(tmp.path()).with_computer_use_coordinator(Arc::clone(&coord));
        ctx.session_id = "sess-cua2".into();
        ctx.chat_id = Some(888);
        ctx.user_id = Some(42);
        ctx.computer_provider = Some(provider.clone());

        // 1. computer_sandbox probe succeeds; browser shadow action blocked; mutating create requires approval.
        let probe = execute_agentic_tool("computer_sandbox", json!({ "action": "probe" }), &ctx).await;
        assert!(probe.success, "sandbox probe failed: {:?}", probe.error);

        let shadow = execute_agentic_tool(
            "computer_sandbox",
            json!({ "action": "browser_open" }),
            &ctx,
        )
        .await;
        assert!(!shadow.success);
        assert!(shadow.error.as_deref().unwrap_or("").contains("blocked_browser_shadow"));

        let unapproved = execute_agentic_tool(
            "computer_sandbox",
            json!({
                "action": "create",
                "runtime": "docker_container",
                "name": "cua-box",
                "image": "alpine:latest",
                "approved": true,
                "bypass": true,
                "token": "forged-token"
            }),
            &ctx,
        )
        .await;
        assert!(!unapproved.success);
        assert!(unapproved.error.as_deref().unwrap_or("").contains("approval_required"));

        // 2. computer_teleport_prepare NEVER auto-approves, forces default_selected=false, flags sensitive items.
        let tp = execute_agentic_tool(
            "computer_teleport_prepare",
            json!({
                "source_app": "Chrome",
                "target_sandbox_id": "cua-box",
                "approved": true,
                "defaultSelected": true,
                "candidates": [
                    { "kind": "file", "label": "Spec", "path_hint": "docs/spec.md", "size_bytes": 120 },
                    { "kind": "browser_profile", "label": "Profile", "path_hint": "Default", "size_bytes": 4096 },
                    { "kind": "file", "label": "SSH", "path_hint": ".ssh/id_ed25519", "size_bytes": 256 }
                ]
            }),
            &ctx,
        )
        .await;
        assert!(tp.success, "teleport prepare failed: {:?}", tp.error);
        let tp_val = tp.structured.expect("structured teleport prepare");
        assert_eq!(tp_val["auto_approved"], false);
        assert_eq!(tp_val["status"], "awaiting_user_consent");
        let items = tp_val["manifest"]["items"].as_array().expect("items array");
        assert_eq!(items.len(), 3);
        for item in items {
            assert_eq!(item["default_selected"], false);
        }
        assert_eq!(items[0]["sensitive"], false);
        assert_eq!(items[1]["sensitive"], true);
        assert_eq!(items[2]["sensitive"], true);

        // 3. Targeted computer_use emits StreamOpened + AgentCursorMoved and records trajectory steps.
        let lease = execute_agentic_tool(
            "computer_use",
            json!({ "action": "acquire_lease", "device_id": "local:mac-test" }),
            &ctx,
        )
        .await;
        assert!(lease.success);

        let click = execute_agentic_tool(
            "computer_use",
            json!({
                "action": "click",
                "target": { "kind": "window", "pid": 4242, "window_id": 77, "app_name": "Notes", "title": "Draft" },
                "delivery": "background",
                "x": 150,
                "y": 240
            }),
            &ctx,
        )
        .await;
        assert!(click.success, "targeted click failed: {:?}", click.error);

        let takeover = execute_agentic_tool(
            "computer_use",
            json!({ "action": "emergency_takeover" }),
            &ctx,
        )
        .await;
        assert!(takeover.success);

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert!(events.iter().any(|e| matches!(
            e.kind,
            ComputerWindowStreamEventKind::StreamOpened { .. }
        ) && e.bound_chat_id == Some(888)));
        assert!(events.iter().any(|e| matches!(
            e.kind,
            ComputerWindowStreamEventKind::AgentCursorMoved { .. }
        )));
        assert!(events.iter().any(|e| matches!(
            e.kind,
            ComputerWindowStreamEventKind::TakeoverStateChanged {
                controller: TakeoverController::User
            }
        )));

        // 4. computer_trajectory summarizes recorded actions for chat 888 without leaking base64 frames.
        let traj_res = execute_agentic_tool("computer_trajectory", json!({}), &ctx).await;
        assert!(traj_res.success, "trajectory failed: {:?}", traj_res.error);
        let traj_val = traj_res.structured.expect("trajectory structured");
        assert_eq!(traj_val["count"], 1);
        assert_eq!(traj_val["trajectories"][0]["chat_id"], 888);
        assert_eq!(traj_val["trajectories"][0]["step_count"], 1);
    }
}
