use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::task::JoinSet;

use crate::acp::{SubagentLifecycleStatus, SubagentLineage};
use crate::computer::cua_executor::{
    FusionPreflightInput, SandboxToolRequest, TargetedCuaRequest, TargetedCuaV2Options,
    WindowStateV2Options, format_cua_refusal_for_llm,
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
    CompactElementTable, ComputerUsePermissionMode, ComputerUsePolicyGate, CuaActionEffect,
    CuaBatchExecutionPlan, CuaBatchInterruptReason, CuaBatchObserveConfig, CuaBatchRequest,
    CuaBatchResult, CuaBatchStep, CuaBatchStepOutcome, CuaClockSample, CuaDriverSidecarConfig,
    CuaFlowOp, CuaFusionPreflightDecision, CuaScriptFlowRunner, CuaTrajectoryBudgetGuard,
    FrameHistoryEntry, InstantClickButton, InstantFrameSize, InstantIntentKind, InstantPointer,
    LiveComputerUseCoordinator, MAX_PROMPT_ELEMENTS, OperatorNormalizer, PlannedBatchStep,
    RawAccessibilityElement, RecoveryHintContext, SandboxRuntimeKind, SidecarAvailability,
    TeleportCandidateInput, TeleportManifestProposalRequest, build_recovery_hint_and_next_call,
    detect_mid_batch_focus_or_dialog_shift, find_unique_stale_token_replacement,
    is_stale_element_token_error,
};
use fabushi_harness::sanitize_tool_arguments;
use fabushi_harness::security::approval::ApprovalLedger;
use gpui_telegram_proto::computer_contracts::{
    ActionTarget, AgentCursorPresenceDto, InputDeliveryMode, ParallelDragStrokeDto, RichCuaAction,
    StatePredicateDto, TakeoverController, TeleportItemKind, TrajectoryStepDto, WindowCaptureMode,
    WindowInfoDto, WindowStateSnapshotDto,
};
use gpui_telegram_proto::remote_control_contracts::{
    CursorMotionStyle, CursorShape, StreamTargetKind, WindowStreamFrameDto, WindowStreamMode,
};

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
        "computer_run_steps" => tool_computer_run_steps(args, ctx).await,
        "computer_clipboard" => tool_computer_clipboard(args, ctx).await,
        "computer_window_manage" => tool_computer_window_manage(args, ctx).await,
        "computer_launch_app" => tool_computer_launch_app(args, ctx).await,
        "computer_invoke_menu" => tool_computer_invoke_menu(args, ctx).await,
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
        "computer_mode" => tool_computer_mode(args, ctx).await,
        "computer_annotate" => tool_computer_annotate(args, ctx).await,
        "computer_instant" => tool_computer_instant(args, ctx).await,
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
    _target: &ActionTarget,
) -> std::result::Result<InputDeliveryMode, String> {
    let raw = args
        .get("delivery")
        .or_else(|| args.get("delivery_mode"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    match raw.as_deref() {
        None | Some("") | Some("auto") => Ok(InputDeliveryMode::Auto),
        Some("background") => Ok(InputDeliveryMode::Background),
        Some("foreground") => Ok(InputDeliveryMode::Foreground),
        Some(other) => Err(format!(
            "Unsupported delivery mode '{other}'; expected auto|background|foreground"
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

fn parse_window_state_v2_options(args: &Value) -> WindowStateV2Options {
    WindowStateV2Options {
        since: args
            .get("since")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        query: args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        tree_format: args
            .get("tree_format")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        include_accessibility_tree: args
            .get("include_accessibility_tree")
            .and_then(Value::as_bool),
        max_image_dimension: args
            .get("max_image_dimension")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .map(|d| d.clamp(256, 4096)),
    }
}

fn format_key_combo_chip_label(key: Option<&str>, modifiers: &[String]) -> Option<String> {
    let k = key.map(str::trim).filter(|s| !s.is_empty())?;
    let mut parts: Vec<String> = modifiers
        .iter()
        .map(|m| match m.trim().to_ascii_lowercase().as_str() {
            "cmd" | "command" | "meta" | "super" => "⌘".to_string(),
            "ctrl" | "control" => "⌃".to_string(),
            "alt" | "option" | "opt" => "⌥".to_string(),
            "shift" => "⇧".to_string(),
            other => other.to_string(),
        })
        .collect();
    parts.push(k.to_string());
    Some(parts.join(""))
}

fn infer_cursor_shape_for_action(action: &str) -> CursorShape {
    match action.trim().to_ascii_lowercase().as_str() {
        "type" | "type_string" | "focus_and_type" | "set_value" => CursorShape::IBeam,
        "drag" | "parallel_mouse_drag" | "mouse_down" => CursorShape::Grabbing,
        "click" | "right_click" | "middle_click" | "double_click" | "triple_click" | "press" => {
            CursorShape::Pointer
        }
        "wait" => CursorShape::Progress,
        _ => CursorShape::Arrow,
    }
}

fn cua_window_bounds_cache() -> &'static std::sync::Mutex<HashMap<(u32, u64), [i32; 4]>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<(u32, u64), [i32; 4]>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn cua_desktop_dims_cache() -> &'static std::sync::Mutex<(u32, u32)> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<(u32, u32)>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new((1280, 720)))
}

fn remember_window_bounds(pid: u32, window_id: u64, bounds: [i32; 4]) {
    if pid == 0 || bounds[2] <= 0 || bounds[3] <= 0 {
        return;
    }
    if let Ok(mut guard) = cua_window_bounds_cache().lock() {
        if guard.len() >= 256 && !guard.contains_key(&(pid, window_id)) {
            if let Some(first_key) = guard.keys().next().copied() {
                guard.remove(&first_key);
            }
        }
        guard.insert((pid, window_id), bounds);
    }
}

fn lookup_window_bounds(pid: u32, window_id: u64) -> Option<[i32; 4]> {
    let guard = cua_window_bounds_cache().lock().ok()?;
    guard
        .get(&(pid, window_id))
        .copied()
        .or_else(|| guard.iter().find(|((p, _), _)| *p == pid).map(|(_, b)| *b))
}

fn remember_desktop_dims(width: u32, height: u32) {
    if width == 0 || height == 0 {
        return;
    }
    if let Ok(mut guard) = cua_desktop_dims_cache().lock() {
        *guard = (width, height);
    }
}

fn lookup_desktop_dims() -> (f32, f32) {
    cua_desktop_dims_cache()
        .lock()
        .ok()
        .map(|g| (g.0.max(1) as f32, g.1.max(1) as f32))
        .unwrap_or((1280.0, 720.0))
}

fn parse_bounds_from_args(args: &Value) -> Option<[i32; 4]> {
    let arr = args
        .get("target_window_bounds")
        .or_else(|| args.get("bounds"))
        .or_else(|| args.get("target").and_then(|t| t.get("bounds")))
        .and_then(Value::as_array)?;
    if arr.len() != 4 {
        return None;
    }
    let out = [
        arr[0].as_i64().and_then(|v| i32::try_from(v).ok())?,
        arr[1].as_i64().and_then(|v| i32::try_from(v).ok())?,
        arr[2].as_i64().and_then(|v| i32::try_from(v).ok())?,
        arr[3].as_i64().and_then(|v| i32::try_from(v).ok())?,
    ];
    (out[2] > 0 && out[3] > 0).then_some(out)
}

#[allow(clippy::too_many_arguments)]
fn build_agent_cursor_presence(
    ctx: &HermesToolContext,
    x: i32,
    y: i32,
    action: &str,
    delivery: InputDeliveryMode,
    target: &StreamTargetKind,
    key: Option<&str>,
    modifiers: &[String],
    explicit_bounds: Option<[i32; 4]>,
) -> AgentCursorPresenceDto {
    let shape = infer_cursor_shape_for_action(action);
    let delivery_chip = match delivery {
        InputDeliveryMode::Background => "bg",
        InputDeliveryMode::Foreground => "fg",
        InputDeliveryMode::Auto => "auto",
    };
    let (target_chip, resolved_bounds) = match target {
        StreamTargetKind::Window {
            pid,
            window_id,
            app_name,
            ..
        } => {
            let chip = if !app_name.trim().is_empty() {
                app_name.trim().to_string()
            } else {
                "window".to_string()
            };
            let b = explicit_bounds.or_else(|| lookup_window_bounds(*pid, *window_id));
            (chip, b)
        }
        StreamTargetKind::Desktop { .. } => ("desktop".to_string(), explicit_bounds),
    };
    let (nx, ny) = if let Some([bx, by, bw, bh]) = resolved_bounds.filter(|b| b[2] > 0 && b[3] > 0)
    {
        let rel_x = if matches!(target, StreamTargetKind::Window { .. }) && x > bw && x >= bx {
            x - bx
        } else {
            x
        };
        let rel_y = if matches!(target, StreamTargetKind::Window { .. }) && y > bh && y >= by {
            y - by
        } else {
            y
        };
        (
            (rel_x as f32 / bw as f32).clamp(0.0, 1.0),
            (rel_y as f32 / bh as f32).clamp(0.0, 1.0),
        )
    } else {
        let (dw, dh) = lookup_desktop_dims();
        ((x as f32 / dw).clamp(0.0, 1.0), (y as f32 / dh).clamp(0.0, 1.0))
    };
    AgentCursorPresenceDto {
        session_id: ctx.session_id.clone(),
        label: ctx
            .bot_name
            .clone()
            .unwrap_or_else(|| "Fabushi Agent".to_string()),
        x,
        y,
        nx,
        ny,
        shape: shape.as_str().to_string(),
        badge: Some("AI".to_string()),
        active_action: Some(action.to_string()),
        is_human: false,
        updated_at_ms: Utc::now().timestamp_millis(),
        cursor_shape: Some(shape),
        motion_style: Some(CursorMotionStyle::SignatureArc),
        key_combo_chip: format_key_combo_chip_label(key, modifiers),
        delivery_chip: Some(delivery_chip.to_string()),
        target_chip: Some(target_chip),
        target_window_bounds: resolved_bounds,
    }
}

fn sync_structured_into_output(res: &mut HermesToolResult) {
    let Some(ref st) = res.structured else {
        return;
    };
    let (mut text_payload, has_screenshot) = strip_frame_data_url_for_text_output(st);
    if has_screenshot {
        if let Some(map) = text_payload.as_object_mut() {
            map.insert("screenshot_attached".into(), json!(true));
            map.entry("screenshot_note".to_string()).or_insert_with(|| {
                json!("Visual screenshot attached in the following multimodal observation message; inspect it directly to read text, contacts, and UI elements.")
            });
        }
    }
    res.output = text_payload.to_string();
}

fn check_cua_session_budget(
    tool_name: &str,
    ctx: &HermesToolContext,
    steps_delta: u32,
    image_tokens_delta: u64,
) -> std::result::Result<(), HermesToolResult> {
    let Some(coord) = ctx.computer_use_coordinator.as_ref() else {
        return Ok(());
    };
    match coord
        .budget_registry()
        .check_and_record(&ctx.session_id, steps_delta, image_tokens_delta, 0.0)
    {
        Ok(_) => Ok(()),
        Err(exceeded) => {
            let mut res = HermesToolResult::err(
                tool_name,
                format!(
                    "CUA budget cap exceeded ({}: {} > {}). {}",
                    exceeded.dimension, exceeded.used_display, exceeded.limit_display, exceeded.hint
                ),
            );
            res.structured = Some(json!({
                "ok": false,
                "budget_exceeded": true,
                "effect": "refused",
                "dimension": exceeded.dimension,
                "used": exceeded.used_display,
                "limit": exceeded.limit_display,
                "hint": exceeded.hint,
            }));
            sync_structured_into_output(&mut res);
            Err(res)
        }
    }
}

fn parse_data_url_to_stream_frame(
    session_id: &str,
    data_url: &str,
    width: u32,
    height: u32,
) -> Option<WindowStreamFrameDto> {
    let trimmed = data_url.trim();
    let rest = trimmed.strip_prefix("data:image/")?;
    let (meta, payload) = rest.split_once(";base64,")?;
    let clean_b64 = payload.trim();
    if clean_b64.is_empty() {
        return None;
    }
    let codec = match meta.trim().to_ascii_lowercase().as_str() {
        "png" => "png",
        "webp" => "webp",
        _ => "jpeg",
    };
    static FRAME_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = FRAME_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(WindowStreamFrameDto {
        session_id: session_id.to_string(),
        seq,
        timestamp_ms: Utc::now().timestamp_millis(),
        width: width.max(1),
        height: height.max(1),
        codec: codec.to_string(),
        is_keyframe: true,
        payload_b64: clean_b64.to_string(),
        cursor_overlay: Vec::new(),
        dirty_rect: None,
    })
}

fn emit_cua_stream_opened_and_frame(
    ctx: &HermesToolContext,
    node_id: &str,
    target: &StreamTargetKind,
    frame_data_url: Option<&str>,
    width_hint: Option<u32>,
    height_hint: Option<u32>,
) {
    let Some(coord) = ctx.computer_use_coordinator.as_ref() else {
        return;
    };
    let bound_chat_id = ctx.chat_id.and_then(|id| u64::try_from(id).ok());
    let effective_node = if node_id.trim().is_empty() {
        "local:desktop"
    } else {
        node_id.trim()
    };
    coord.emit_stream_opened(
        ctx.session_id.clone(),
        bound_chat_id,
        effective_node.to_string(),
        target.clone(),
        None,
        WindowStreamMode::Watch,
        Some("native".to_string()),
    );
    if let Some(url) = frame_data_url.filter(|s| !s.trim().is_empty()) {
        if let Some(frame) = parse_data_url_to_stream_frame(
            &ctx.session_id,
            url,
            width_hint.unwrap_or(1280),
            height_hint.unwrap_or(720),
        ) {
            coord.emit_frame_updated(
                ctx.session_id.clone(),
                bound_chat_id,
                effective_node.to_string(),
                target.clone(),
                frame,
            );
        }
    }
}

fn extract_frame_dims_from_stdout(stdout: &str) -> (Option<u32>, Option<u32>, Option<String>) {
    let Ok(parsed) = serde_json::from_str::<Value>(stdout) else {
        return (None, None, None);
    };
    if let (Some(pid), Some(bounds)) = (
        parsed.get("pid").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()),
        parsed.get("bounds").and_then(Value::as_array),
    ) {
        if bounds.len() == 4 {
            if let (Some(bx), Some(by), Some(bw), Some(bh)) = (
                bounds[0].as_i64().and_then(|v| i32::try_from(v).ok()),
                bounds[1].as_i64().and_then(|v| i32::try_from(v).ok()),
                bounds[2].as_i64().and_then(|v| i32::try_from(v).ok()),
                bounds[3].as_i64().and_then(|v| i32::try_from(v).ok()),
            ) {
                let wid = parsed.get("window_id").and_then(Value::as_u64).unwrap_or(0);
                remember_window_bounds(pid, wid, [bx, by, bw, bh]);
            }
        }
    }
    let lw = parsed
        .get("logical_width")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0);
    let lh = parsed
        .get("logical_height")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0);
    if let (Some(w), Some(h)) = (lw, lh) {
        if parsed.get("pid").is_none() {
            remember_desktop_dims(w, h);
        }
    }
    let w = parsed
        .get("image_width")
        .or_else(|| parsed.get("logical_width"))
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0);
    let h = parsed
        .get("image_height")
        .or_else(|| parsed.get("logical_height"))
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0);
    let url = parsed
        .get("post_frame_data_url")
        .or_else(|| parsed.get("frame_data_url"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string);
    (w, h, url)
}

fn attach_recovery_guidance_if_needed(
    tool_name: &str,
    action: &str,
    pid: Option<u32>,
    window_id: Option<u64>,
    delivery: Option<InputDeliveryMode>,
    res: &mut HermesToolResult,
) {
    {
        let Some(Value::Object(ref mut map)) = res.structured else {
            return;
        };
        let owned_effect: Option<CuaActionEffect> = map
            .get("effect")
            .and_then(Value::as_str)
            .and_then(CuaActionEffect::parse_opt)
            .or_else(|| {
                map.get("stdout")
                    .and_then(Value::as_str)
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .and_then(|v| {
                        v.get("effect")
                            .and_then(Value::as_str)
                            .and_then(CuaActionEffect::parse_opt)
                    })
            });
        let effect = if !res.success {
            CuaActionEffect::Refused
        } else {
            owned_effect.unwrap_or(CuaActionEffect::Confirmed)
        };
        if effect == CuaActionEffect::Confirmed && res.success {
            return;
        }
        let refusal_code = map
            .get("refusal_code")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let raw_error = res
            .error
            .clone()
            .or_else(|| map.get("stderr").and_then(Value::as_str).map(ToString::to_string));
        let guidance = build_recovery_hint_and_next_call(&RecoveryHintContext {
            tool_name: tool_name.to_string(),
            action: action.to_string(),
            effect,
            refusal_code,
            raw_error,
            pid,
            window_id,
            delivery,
            ..Default::default()
        });
        map.entry("effect".to_string())
            .or_insert_with(|| json!(effect.as_str()));
        map.entry("hint".to_string())
            .or_insert_with(|| json!(guidance.hint));
        if let Some(nc) = guidance.next_call {
            map.entry("next_call".to_string()).or_insert(nc);
        }
        if let Some(esc) = guidance.recommended_escalation {
            map.entry("recommended_escalation".to_string())
                .or_insert_with(|| json!(esc));
        }
    }
    sync_structured_into_output(res);
}

fn build_rich_action_from_args(action: &str, args: &Value) -> Option<RichCuaAction> {
    match action {
        "mouse_down" => Some(RichCuaAction::MouseDown {
            x: args.get("x").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok()),
            y: args.get("y").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok()),
            button: args
                .get("button")
                .and_then(Value::as_str)
                .map(ToString::to_string),
        }),
        "mouse_up" => Some(RichCuaAction::MouseUp {
            x: args.get("x").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok()),
            y: args.get("y").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok()),
            button: args
                .get("button")
                .and_then(Value::as_str)
                .map(ToString::to_string),
        }),
        "parallel_mouse_drag" => {
            let strokes: Vec<ParallelDragStrokeDto> = args
                .get("strokes")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            (!strokes.is_empty()).then_some(RichCuaAction::ParallelMouseDrag { strokes })
        }
        "focus_and_type" => {
            let coord_arr = args.get("coordinate").and_then(Value::as_array);
            let x = args
                .get("x")
                .or_else(|| coord_arr.and_then(|a| a.first()))
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok())?;
            let y = args
                .get("y")
                .or_else(|| coord_arr.and_then(|a| a.get(1)))
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok())?;
            let text = args
                .get("text")
                .or_else(|| args.get("value"))
                .and_then(Value::as_str)?
                .to_string();
            Some(RichCuaAction::FocusAndType {
                x,
                y,
                text,
                replace: args.get("replace").and_then(Value::as_bool).unwrap_or(false),
                submit_enter: args
                    .get("submit_enter")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        }
        _ => None,
    }
}

fn build_cua_error_result(tool_name: &str, raw_err: &str) -> HermesToolResult {
    let safe_err = redact_cloud_secrets(raw_err);
    let (formatted, refusal) = format_cua_refusal_for_llm(&safe_err);
    let mut res = HermesToolResult::err(tool_name, formatted);
    let guidance = build_recovery_hint_and_next_call(&RecoveryHintContext {
        tool_name: tool_name.to_string(),
        action: tool_name.to_string(),
        effect: CuaActionEffect::Refused,
        refusal_code: refusal.as_ref().map(|r| r.code.clone()),
        raw_error: Some(safe_err.clone()),
        ..Default::default()
    });
    let mut map = serde_json::Map::new();
    map.insert("ok".into(), json!(false));
    map.insert("effect".into(), json!("refused"));
    map.insert("error".into(), json!(safe_err));
    map.insert("hint".into(), json!(guidance.hint));
    if let Some(nc) = guidance.next_call {
        map.insert("next_call".into(), nc);
    }
    if let Some(r) = refusal {
        map.insert("refusal_code".into(), json!(r.code));
        map.insert("recommended_escalation".into(), json!(r.recommended_escalation));
        map.insert("escalation_guidance".into(), json!(r.guidance));
    }
    res.structured = Some(Value::Object(map));
    sync_structured_into_output(&mut res);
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
    let sanitized = sanitize_cua_tool_args(&raw_args);
    let Some(raw_action_name) = sanitized.get("action").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("computer_use", "Missing required 'action'");
    };
    let normalized_call = OperatorNormalizer::normalize(raw_action_name, &sanitized, None);
    let action_name = normalized_call.action.as_str();
    let args = normalized_call.args;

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
            let target_device = broker
                .active_lease()
                .map(|l| l.target_device_id.clone())
                .unwrap_or_else(|| "local:desktop".to_string());
            let lease_id = args
                .get("lease_id")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
                .or_else(|| broker.active_lease().map(|l| l.lease_id.clone()))
                .unwrap_or_default();
            let ok = broker.release_lease(&lease_id);
            if ok {
                if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
                    let bound_chat_id = ctx.chat_id.and_then(|id| u64::try_from(id).ok());
                    coord.emit_stream_closed(
                        ctx.session_id.clone(),
                        bound_chat_id,
                        target_device,
                        StreamTargetKind::Desktop { display_id: None },
                        "lease_released",
                    );
                }
            }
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
                coord.fusion().mark_session_stopped(
                    &ctx.session_id,
                    Utc::now().timestamp_millis().max(0) as u64,
                );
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
        "invoke_menu" => {
            let mut sub_args = args.clone();
            if let Ok(ActionTarget::Window { pid, window_id }) = parse_cua_target_arg(&args) {
                if let Some(map) = sub_args.as_object_mut() {
                    map.entry("pid".to_string()).or_insert_with(|| json!(pid));
                    map.entry("window_id".to_string())
                        .or_insert_with(|| json!(window_id));
                }
            }
            if let Some(mp) = args.get("menu_path").cloned() {
                if let Some(map) = sub_args.as_object_mut() {
                    map.entry("path".to_string()).or_insert(mp);
                }
            }
            let mut res = tool_computer_invoke_menu(sub_args, ctx).await;
            res.tool_name = "computer_use".to_string();
            res
        }
        "window_manage" => {
            let mut sub_args = args.clone();
            if let Ok(ActionTarget::Window { pid, window_id }) = parse_cua_target_arg(&args) {
                if let Some(map) = sub_args.as_object_mut() {
                    map.entry("pid".to_string()).or_insert_with(|| json!(pid));
                    map.entry("window_id".to_string())
                        .or_insert_with(|| json!(window_id));
                }
            }
            if let Some(wop) = args.get("window_op").cloned() {
                if let Some(map) = sub_args.as_object_mut() {
                    map.insert("op".to_string(), wop);
                }
            }
            let mut res = tool_computer_window_manage(sub_args, ctx).await;
            res.tool_name = "computer_use".to_string();
            res
        }
        "launch_app" | "kill_app" => {
            let mut sub_args = args.clone();
            if let Some(map) = sub_args.as_object_mut() {
                map.insert(
                    "action".to_string(),
                    json!(if action_name == "kill_app" { "kill" } else { "launch" }),
                );
                if let Some(tapp) = args.get("target_app").cloned() {
                    map.insert("target".to_string(), tapp);
                }
                if let Some(la) = args.get("launch_args").cloned() {
                    map.entry("args".to_string()).or_insert(la);
                }
                if let Some(lu) = args.get("launch_urls").cloned() {
                    map.entry("urls".to_string()).or_insert(lu);
                }
            }
            let mut res = tool_computer_launch_app(sub_args, ctx).await;
            res.tool_name = "computer_use".to_string();
            res
        }
        "clipboard_read" | "clipboard_write" => {
            let mut sub_args = args.clone();
            if let Some(map) = sub_args.as_object_mut() {
                map.insert(
                    "op".to_string(),
                    json!(if action_name == "clipboard_read" { "read" } else { "write" }),
                );
            }
            let mut res = tool_computer_clipboard(sub_args, ctx).await;
            res.tool_name = "computer_use".to_string();
            res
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
            let v2_opts = parse_window_state_v2_options(&args);
            let node_id = extract_node_id_arg(&args);
            let stream_target = StreamTargetKind::Window {
                pid,
                window_id: window_id.unwrap_or(0),
                app_name: String::new(),
                title: String::new(),
            };
            match CuaExecutor::get_window_state_v2_via_provider(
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
                v2_opts,
            )
            .await
            {
                Ok(out) => {
                    let (w, h, stdout_url) = extract_frame_dims_from_stdout(&out.stdout);
                    emit_cua_stream_opened_and_frame(
                        ctx,
                        &out.node_id,
                        &stream_target,
                        out.frame_data_url.as_deref().or(stdout_url.as_deref()),
                        w,
                        h,
                    );
                    cua_json_output_to_tool_result("computer_use", "snapshot", out)
                }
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
        | "middle_click"
        | "double_click"
        | "triple_click"
        | "mouse_down"
        | "mouse_up"
        | "move"
        | "move_cursor"
        | "scroll"
        | "drag"
        | "parallel_mouse_drag"
        | "type"
        | "type_string"
        | "focus_and_type"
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
                || args.get("som_id").is_some_and(|v| !v.is_null())
                || args.get("capture_id").is_some_and(|v| !v.is_null())
                || args.get("coord_space").is_some_and(|v| !v.is_null())
                || args.get("include_post_screenshot").is_some_and(|v| !v.is_null())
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
                        | "focus_and_type"
                        | "key"
                        | "drag"
                        | "parallel_mouse_drag"
                        | "hotkey"
                        | "activate"
                        | "focus_window"
                        | "raise"
                        | "press"
                        | "focus"
                        | "set_value"
                        | "double_click"
                        | "triple_click"
                        | "right_click"
                        | "middle_click"
                        | "mouse_down"
                        | "mouse_up"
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

            if action_name != "screenshot" && action_name != "wait" {
                if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
                    let preflight_shortcut = format_fusion_shortcut_from_args(&args);
                    let preflight_text = args
                        .get("text")
                        .or_else(|| args.get("value"))
                        .and_then(Value::as_str);
                    let preflight_point = args
                        .get("x")
                        .and_then(Value::as_f64)
                        .zip(args.get("y").and_then(Value::as_f64));
                    let preflight_label = args
                        .get("expected_label")
                        .or_else(|| args.get("target_label"))
                        .or_else(|| args.get("label"))
                        .and_then(Value::as_str);
                    let preflight_risk = args
                        .get("risk_score")
                        .and_then(Value::as_f64)
                        .map(|v| v as f32);
                    let now_ms = Utc::now().timestamp_millis().max(0) as u64;
                    let preflight = CuaExecutor::fusion_preflight_tool_call(
                        coord,
                        FusionPreflightInput {
                            session_id: &ctx.session_id,
                            tool_name: "computer_use",
                            verb: Some(action_name),
                            text_payload: preflight_text,
                            shortcut: preflight_shortcut.as_deref(),
                            target_point: preflight_point,
                            target_element_label: preflight_label,
                            llm_risk_score: preflight_risk,
                            action_signature: None,
                            ring_changes: None,
                            now_ms,
                            os: None,
                        },
                    );
                    match preflight.decision {
                        CuaFusionPreflightDecision::Allow => {}
                        CuaFusionPreflightDecision::Refuse { code, message, .. } => {
                            return build_cua_error_result(
                                "computer_use",
                                &format!("[{code}] {message}"),
                            );
                        }
                        CuaFusionPreflightDecision::RequireConfirmation {
                            reason,
                            target_description,
                            ..
                        } => {
                            let summary = format!(
                                "computer_use({action_name} -> {target_description}): {reason}"
                            );
                            let detailed = super::security::DetailedRiskAssessment {
                                assessment: super::security::RiskAssessment::Caution,
                                rule_id: Some("cua_safety_floor_confirm".to_string()),
                                category: Some("computer_use".to_string()),
                                reason: Some(reason),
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
                    }
                }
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
                            "targeted_action requires 'sub_action' or 'op' (e.g. press, click, right_click, double_click, move, scroll, drag, type, focus_and_type, key, hotkey, focus, set_value)",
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
                let som_id = args
                    .get("som_id")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|&id| id > 0);
                let capture_id = args
                    .get("capture_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let coord_space = args
                    .get("coord_space")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let is_mutating_single =
                    !matches!(effective_action.as_str(), "screenshot" | "wait");
                let include_post_screenshot = args
                    .get("include_post_screenshot")
                    .and_then(Value::as_bool)
                    .or(is_mutating_single.then_some(true));
                if is_mutating_single {
                    let est_img = if include_post_screenshot == Some(true) {
                        CuaTrajectoryBudgetGuard::estimate_image_tokens(1280, 720)
                    } else {
                        0
                    };
                    if let Err(budget_err) =
                        check_cua_session_budget("computer_use", ctx, 1, est_img)
                    {
                        return budget_err;
                    }
                }
                let button = args
                    .get("button")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let rich_action = build_rich_action_from_args(&effective_action, &args);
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
                    key: key.clone(),
                    modifiers: modifiers.clone(),
                    expected_frame_id,
                };
                let v2_opts = TargetedCuaV2Options {
                    som_id,
                    capture_id,
                    coord_space,
                    include_post_screenshot,
                    rich_action,
                    button,
                };
                let step_started = std::time::Instant::now();
                let bound_chat_id = ctx.chat_id.and_then(|id| u64::try_from(id).ok());
                let stream_target = action_target_to_stream_target(&target, &args);
                let explicit_bounds = parse_bounds_from_args(&args);
                let target_node_label = resolved_node
                    .clone()
                    .unwrap_or_else(|| lease.target_device_id.clone());
                let (target_pid, target_wid) = match target {
                    ActionTarget::Window { pid, window_id } => (Some(pid), Some(window_id)),
                    ActionTarget::Desktop { .. } => (None, None),
                };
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
                            build_agent_cursor_presence(
                                ctx,
                                cx,
                                cy,
                                &targeted_req.action,
                                delivery,
                                &stream_target,
                                key.as_deref(),
                                &modifiers,
                                explicit_bounds,
                            ),
                        );
                    }
                }
                return match CuaExecutor::execute_targeted_action_with_options_via_provider(
                    &targeted_req,
                    &v2_opts,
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
                        let (w, h, stdout_url) = extract_frame_dims_from_stdout(&out.stdout);
                        let effective_frame_url =
                            out.frame_data_url.as_deref().or(stdout_url.as_deref());
                        if effective_frame_url.is_some() {
                            emit_cua_stream_opened_and_frame(
                                ctx,
                                &out_node_id,
                                &stream_target,
                                effective_frame_url,
                                w,
                                h,
                            );
                        }
                        let mut batch_nudge: Option<String> = None;
                        if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
                            if out.ok && targeted_req.action != "screenshot" && targeted_req.action != "wait" {
                                batch_nudge = coord
                                    .batch_nudge_tracker()
                                    .record_single_action(&ctx.session_id);
                            }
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
                                    after_frame_b64: effective_frame_url.map(ToString::to_string),
                                    click_marker_frame_b64: None,
                                    verify_passed: Some(out.ok),
                                    verify_summary: (!out.ok && !out.stderr.trim().is_empty())
                                        .then(|| redact_cloud_secrets(&out.stderr)),
                                    duration_ms: step_started.elapsed().as_millis() as u64,
                                },
                            );
                            let now_f64 = Utc::now().timestamp_millis() as f64;
                            let elapsed_f64 = step_started.elapsed().as_secs_f64() * 1000.0;
                            CuaExecutor::fusion_record_clocks(
                                coord,
                                &ctx.session_id,
                                CuaClockSample {
                                    cmd_id: format!("c_{}", Utc::now().timestamp_micros()),
                                    turn: 0,
                                    index: 0,
                                    command: targeted_req.action.clone(),
                                    frame_seq: targeted_req.expected_frame_id.unwrap_or(0),
                                    line_done_ms: Some((now_f64 - elapsed_f64).max(0.0)),
                                    dispatched_ms: Some(now_f64),
                                    verdict: Some(if out.ok { "ok" } else { "error" }.to_string()),
                                    error: (!out.ok && !out.stderr.trim().is_empty())
                                        .then(|| redact_cloud_secrets(&out.stderr)),
                                    ..CuaClockSample::default()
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
                        let mut synced_structured = false;
                        if let Some(Value::Object(ref mut map)) = res.structured {
                            map.insert("generation".into(), json!(generation));
                            map.insert("lease_id".into(), json!(lease.lease_id));
                            map.insert(
                                "target".into(),
                                serde_json::to_value(&target).unwrap_or(Value::Null),
                            );
                            map.insert("delivery".into(), json!(delivery.as_str()));
                            if let Some(nudge) = batch_nudge {
                                map.insert("batch_nudge".into(), json!(nudge));
                                synced_structured = true;
                            }
                        }
                        attach_recovery_guidance_if_needed(
                            "computer_use",
                            &targeted_req.action,
                            target_pid,
                            target_wid,
                            Some(delivery),
                            &mut res,
                        );
                        if synced_structured {
                            sync_structured_into_output(&mut res);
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
                if !matches!(cua, CuaAction::Wait { .. }) {
                    let est_img = if matches!(cua, CuaAction::TakeScreenshot) {
                        CuaTrajectoryBudgetGuard::estimate_image_tokens(1280, 720)
                    } else {
                        0
                    };
                    if let Err(budget_err) =
                        check_cua_session_budget("computer_use", ctx, 1, est_img)
                    {
                        return budget_err;
                    }
                }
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

                let desktop_target = StreamTargetKind::Desktop { display_id: None };
                let bound_chat_id = ctx.chat_id.and_then(|id| u64::try_from(id).ok());
                let node_label = resolved_node
                    .clone()
                    .unwrap_or_else(|| lease.target_device_id.clone());
                let step_started = std::time::Instant::now();
                if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
                    if !matches!(cua, CuaAction::Wait { .. }) {
                        coord.emit_stream_opened(
                            ctx.session_id.clone(),
                            bound_chat_id,
                            node_label.clone(),
                            desktop_target.clone(),
                            None,
                            WindowStreamMode::Watch,
                            Some("native".to_string()),
                        );
                    }
                    if let CuaAction::Click { x, y, .. } | CuaAction::MoveCursor { x, y } = &cua {
                        coord.emit_agent_cursor_moved(
                            ctx.session_id.clone(),
                            bound_chat_id,
                            node_label.clone(),
                            desktop_target.clone(),
                            build_agent_cursor_presence(
                                ctx,
                                *x,
                                *y,
                                action_name,
                                InputDeliveryMode::Auto,
                                &desktop_target,
                                None,
                                &[],
                                None,
                            ),
                        );
                    }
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
                        let out_node = if out.node_id.trim().is_empty() {
                            node_label.clone()
                        } else {
                            out.node_id.clone()
                        };
                        let (w, h, stdout_url) = extract_frame_dims_from_stdout(&out.stdout);
                        let eff_url = out.frame_data_url.as_deref().or(stdout_url.as_deref());
                        if eff_url.is_some() {
                            emit_cua_stream_opened_and_frame(
                                ctx,
                                &out_node,
                                &desktop_target,
                                eff_url,
                                w,
                                h,
                            );
                        }
                        let mut batch_nudge: Option<String> = None;
                        if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
                            if out.ok && !matches!(cua, CuaAction::TakeScreenshot | CuaAction::Wait { .. }) {
                                batch_nudge = coord
                                    .batch_nudge_tracker()
                                    .record_single_action(&ctx.session_id);
                            }
                            let (cx, cy) = match &cua {
                                CuaAction::Click { x, y, .. } | CuaAction::MoveCursor { x, y } => {
                                    (Some(*x), Some(*y))
                                }
                                _ => (None, None),
                            };
                            let _ = coord.record_trajectory_step_for_scope(
                                bound_chat_id,
                                &out_node,
                                &desktop_target.display_label(),
                                TrajectoryStepDto {
                                    step_index: 0,
                                    timestamp_ms: Utc::now().timestamp_millis(),
                                    action_name: action_name.to_string(),
                                    target_summary: desktop_target.display_label(),
                                    cursor_x: cx,
                                    cursor_y: cy,
                                    delivery_mode: InputDeliveryMode::Auto,
                                    before_frame_b64: None,
                                    after_frame_b64: eff_url.map(ToString::to_string),
                                    click_marker_frame_b64: None,
                                    verify_passed: Some(out.ok),
                                    verify_summary: (!out.ok && !out.stderr.trim().is_empty())
                                        .then(|| redact_cloud_secrets(&out.stderr)),
                                    duration_ms: step_started.elapsed().as_millis() as u64,
                                },
                            );
                        }
                        let proto = CuaExecutor::action_to_protocol(&cua);
                        let mut res = exec_output_to_tool_result("computer_use", out);
                        let mut synced_structured = false;
                        if let Some(Value::Object(ref mut map)) = res.structured {
                            map.insert("generation".into(), json!(generation));
                            map.insert("lease_id".into(), json!(lease.lease_id));
                            map.insert(
                                "protocol_action".into(),
                                serde_json::to_value(&proto).unwrap_or(Value::Null),
                            );
                            if let Some(nudge) = batch_nudge {
                                map.insert("batch_nudge".into(), json!(nudge));
                                synced_structured = true;
                            }
                        }
                        attach_recovery_guidance_if_needed(
                            "computer_use",
                            action_name,
                            None,
                            None,
                            Some(InputDeliveryMode::Auto),
                            &mut res,
                        );
                        if synced_structured {
                            sync_structured_into_output(&mut res);
                        }
                        return res;
                    }
                    Err(e) => {
                        return build_cua_error_result("computer_use", &e.to_string());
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

    // Deterministic deny-before-exec guard for protected installed `.fapp` plugins.
    if let Ok(sec) = ctx.security.read() {
        let check_cwd = cwd
            .as_deref()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| ctx.workspace_root.clone());
        if let Err(denial) = sec.check_app_source_command(&command, &check_cwd) {
            return HermesToolResult::err("computer_exec", denial.message);
        }
    }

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
    if targets_local_computer {
        if let Ok(sec) = ctx.security.read() {
            if let Err(denial) = sec.check_app_source_path(std::path::Path::new(&path)) {
                return HermesToolResult::err("computer_file", denial.message);
            }
        }
    }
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
        "right_click" => "right_click",
        "double_click" => "double_click",
        "middle_click" => "middle_click",
        "move" => "move",
        "type" => "type",
        "key" => "key",
        other => {
            return HermesToolResult::err(
                "computer_screen",
                format!(
                    "Unsupported computer_screen op '{other}'; expected capture|click|right_click|double_click|middle_click|move|type|key"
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
    let button = args
        .get("button")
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

    let est_img = if op == "capture_screen" {
        CuaTrajectoryBudgetGuard::estimate_image_tokens(1280, 720)
    } else {
        0
    };
    if let Err(budget_err) = check_cua_session_budget("computer_screen", ctx, 1, est_img) {
        return budget_err;
    }

    let desktop_target = StreamTargetKind::Desktop { display_id: None };
    let bound_chat_id = ctx.chat_id.and_then(|id| u64::try_from(id).ok());
    let node_label = node_id.clone().unwrap_or_else(|| "local:desktop".to_string());
    let step_started = std::time::Instant::now();
    if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
        coord.emit_stream_opened(
            ctx.session_id.clone(),
            bound_chat_id,
            node_label.clone(),
            desktop_target.clone(),
            None,
            WindowStreamMode::Watch,
            Some("native".to_string()),
        );
        if let (Some(cx), Some(cy)) = (x, y) {
            coord.emit_agent_cursor_moved(
                ctx.session_id.clone(),
                bound_chat_id,
                node_label.clone(),
                desktop_target.clone(),
                build_agent_cursor_presence(
                    ctx,
                    cx,
                    cy,
                    op,
                    InputDeliveryMode::Auto,
                    &desktop_target,
                    key.as_deref(),
                    &[],
                    None,
                ),
            );
        }
    }

    let req = AgentComputerExecInput {
        node_id,
        caller_bot_id: bot_id,
        op: op.to_string(),
        x,
        y,
        text,
        key,
        button,
        ..Default::default()
    };

    match provider.execute_on_computer(user_id, req).await {
        Ok(out) => {
            let out_node = if out.node_id.trim().is_empty() {
                node_label
            } else {
                out.node_id.clone()
            };
            let (w, h, stdout_url) = extract_frame_dims_from_stdout(&out.stdout);
            emit_cua_stream_opened_and_frame(
                ctx,
                &out_node,
                &desktop_target,
                out.frame_data_url.as_deref().or(stdout_url.as_deref()),
                w,
                h,
            );
            let mut batch_nudge: Option<String> = None;
            if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
                if out.ok && op != "capture_screen" {
                    batch_nudge = coord
                        .batch_nudge_tracker()
                        .record_single_action(&ctx.session_id);
                }
                let _ = coord.record_trajectory_step_for_scope(
                    bound_chat_id,
                    &out_node,
                    &desktop_target.display_label(),
                    TrajectoryStepDto {
                        step_index: 0,
                        timestamp_ms: Utc::now().timestamp_millis(),
                        action_name: op.to_string(),
                        target_summary: desktop_target.display_label(),
                        cursor_x: x,
                        cursor_y: y,
                        delivery_mode: InputDeliveryMode::Auto,
                        before_frame_b64: None,
                        after_frame_b64: out
                            .frame_data_url
                            .as_deref()
                            .or(stdout_url.as_deref())
                            .map(ToString::to_string),
                        click_marker_frame_b64: None,
                        verify_passed: Some(out.ok),
                        verify_summary: (!out.ok && !out.stderr.trim().is_empty())
                            .then(|| redact_cloud_secrets(&out.stderr)),
                        duration_ms: step_started.elapsed().as_millis() as u64,
                    },
                );
            }
            let mut res = exec_output_to_tool_result("computer_screen", out);
            let mut synced_structured = false;
            if let (Some(nudge), Some(Value::Object(map))) =
                (batch_nudge, res.structured.as_mut())
            {
                map.insert("batch_nudge".into(), json!(nudge));
                synced_structured = true;
            }
            attach_recovery_guidance_if_needed(
                "computer_screen",
                op,
                None,
                None,
                Some(InputDeliveryMode::Auto),
                &mut res,
            );
            if synced_structured {
                sync_structured_into_output(&mut res);
            }
            res
        }
        Err(err) => build_cua_error_result("computer_screen", &err.to_string()),
    }
}

fn strip_frame_data_url_for_text_output(value: &Value) -> (Value, bool) {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            let mut stripped = false;
            for (k, v) in map {
                if k == "frame_data_url" || k == "post_frame_data_url" {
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
    if let Ok(wins) = serde_json::from_str::<Vec<WindowInfoDto>>(&safe_win_stdout) {
        for w in &wins {
            remember_window_bounds(w.pid, w.window_id, w.bounds);
        }
    }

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
    let v2_opts = parse_window_state_v2_options(&args);
    let node_id = extract_node_id_arg(&args);

    match CuaExecutor::get_window_state_v2_via_provider(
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
        v2_opts,
    )
    .await
    {
        Ok(out) => {
            let (w, h, stdout_url) = extract_frame_dims_from_stdout(&out.stdout);
            let parsed_snap = serde_json::from_str::<WindowStateSnapshotDto>(&out.stdout).ok();
            if let (Some(coord), Some(snap)) =
                (ctx.computer_use_coordinator.as_ref(), parsed_snap.as_ref())
            {
                let frame_w = snap.image_width.unwrap_or(snap.logical_width).max(1);
                let frame_h = snap.image_height.unwrap_or(snap.logical_height).max(1);
                let ts_ms = snap.captured_at_ms.max(0) as u64;
                let fusion = coord.fusion();
                fusion.record_frame_history(
                    &ctx.session_id,
                    FrameHistoryEntry {
                        seq: snap.frame_id,
                        ts_ms,
                        verified_t_ms: ts_ms,
                        width: frame_w,
                        height: frame_h,
                        display_id: 0,
                        changed_rect: None,
                        is_heartbeat: false,
                    },
                );
                fusion.set_planning_frame(&ctx.session_id, snap.frame_id, ts_ms);
                if let Some(root_ax) = snap.tree.as_ref() {
                    let raw_root = RawAccessibilityElement::from_proto_node(root_ax, pid);
                    let table = CompactElementTable::build(
                        format!("e{}", snap.frame_id),
                        snap.frame_id,
                        frame_w,
                        frame_h,
                        &[raw_root],
                        Some(pid),
                        MAX_PROMPT_ELEMENTS,
                    );
                    fusion.update_element_table(&ctx.session_id, table);
                }
            }
            let stream_target = StreamTargetKind::Window {
                pid,
                window_id: parsed_snap
                    .as_ref()
                    .map(|s| s.window_id)
                    .or(window_id)
                    .unwrap_or(0),
                app_name: String::new(),
                title: parsed_snap.map(|s| s.title).unwrap_or_default(),
            };
            emit_cua_stream_opened_and_frame(
                ctx,
                &out.node_id,
                &stream_target,
                out.frame_data_url.as_deref().or(stdout_url.as_deref()),
                w,
                h,
            );
            cua_json_output_to_tool_result("computer_window_state", "snapshot", out)
        }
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
        Ok(out) => {
            let (w, h, stdout_url) = extract_frame_dims_from_stdout(&out.stdout);
            let url = out.frame_data_url.as_deref().or(stdout_url.as_deref());
            if url.is_some() {
                emit_cua_stream_opened_and_frame(
                    ctx,
                    &out.node_id,
                    &StreamTargetKind::Window {
                        pid,
                        window_id,
                        app_name: String::new(),
                        title: String::new(),
                    },
                    url,
                    w,
                    h,
                );
            }
            cua_json_output_to_tool_result("computer_verify_state", "verification", out)
        }
        Err(err) => build_cua_error_result("computer_verify_state", &err.to_string()),
    }
}

async fn tool_computer_clipboard(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let args = sanitize_cua_tool_args(&raw_args);
    let (provider, user_id, bot_id) =
        match require_computer_provider_and_user("computer_clipboard", ctx) {
            Ok(v) => v,
            Err(err_res) => return err_res,
        };
    let op = args
        .get("op")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let node_id = extract_node_id_arg(&args);

    match op.as_str() {
        "read" | "get" => {
            let include_text = args
                .get("include_text")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            match CuaExecutor::clipboard_read_via_provider(
                provider.as_ref(),
                user_id,
                bot_id,
                node_id,
                include_text,
            )
            .await
            {
                Ok(out) => cua_json_output_to_tool_result("computer_clipboard", "clipboard", out),
                Err(err) => build_cua_error_result("computer_clipboard", &err.to_string()),
            }
        }
        "write" | "set" => {
            if matches!(
                ctx.bot_access_level,
                Some(fabushi_harness::security::BotAccessLevel::Ask)
            ) {
                let detailed = super::security::DetailedRiskAssessment {
                    assessment: super::security::RiskAssessment::Caution,
                    rule_id: Some("caution_computer_clipboard_write".to_string()),
                    category: Some("computer_use".to_string()),
                    reason: Some("Writing to host clipboard requires approval in Ask mode".into()),
                };
                match super::approval_gate::require_live_tool_approval(
                    "computer_clipboard",
                    "clipboard_write",
                    &detailed,
                    None,
                    ctx,
                )
                .await
                {
                    Ok(Some(prompt_res)) => return prompt_res,
                    Ok(None) => {}
                    Err(denied) => return HermesToolResult::err("computer_clipboard", denied),
                }
            }
            let text = args.get("text").and_then(Value::as_str).map(ToString::to_string);
            let image_path = args
                .get("image_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let file_path = args
                .get("file_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            match CuaExecutor::clipboard_write_via_provider(
                provider.as_ref(),
                user_id,
                bot_id,
                node_id,
                text,
                image_path,
                file_path,
            )
            .await
            {
                Ok(out) => cua_json_output_to_tool_result("computer_clipboard", "clipboard", out),
                Err(err) => build_cua_error_result("computer_clipboard", &err.to_string()),
            }
        }
        other => HermesToolResult::err(
            "computer_clipboard",
            format!("Unsupported computer_clipboard op '{other}'; expected 'read' or 'write'"),
        ),
    }
}

async fn tool_computer_window_manage(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let args = sanitize_cua_tool_args(&raw_args);
    let (provider, user_id, bot_id) =
        match require_computer_provider_and_user("computer_window_manage", ctx) {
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
            "computer_window_manage",
            "Missing required positive integer 'pid' parameter",
        );
    };
    let Some(window_id) = args.get("window_id").and_then(Value::as_u64) else {
        return HermesToolResult::err(
            "computer_window_manage",
            "Missing required integer 'window_id' parameter",
        );
    };
    let Some(op) = args
        .get("op")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| {
            matches!(
                s.as_str(),
                "activate" | "minimize" | "maximize" | "restore" | "close" | "set_frame"
            )
        })
    else {
        return HermesToolResult::err(
            "computer_window_manage",
            "Missing or invalid 'op'; expected activate|minimize|maximize|restore|close|set_frame",
        );
    };
    let x = args.get("x").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok());
    let y = args.get("y").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok());
    let width = args
        .get("width")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0);
    let height = args
        .get("height")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0);
    let node_id = extract_node_id_arg(&args);

    match CuaExecutor::window_manage_via_provider(
        provider.as_ref(),
        user_id,
        bot_id,
        node_id,
        ctx.session_id.clone(),
        pid,
        window_id,
        op,
        x,
        y,
        width,
        height,
    )
    .await
    {
        Ok(out) => {
            emit_cua_stream_opened_and_frame(
                ctx,
                &out.node_id,
                &StreamTargetKind::Window {
                    pid,
                    window_id,
                    app_name: String::new(),
                    title: String::new(),
                },
                out.frame_data_url.as_deref(),
                None,
                None,
            );
            cua_json_output_to_tool_result("computer_window_manage", "window", out)
        }
        Err(err) => build_cua_error_result("computer_window_manage", &err.to_string()),
    }
}

async fn tool_computer_launch_app(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let args = sanitize_cua_tool_args(&raw_args);
    let (provider, user_id, bot_id) =
        match require_computer_provider_and_user("computer_launch_app", ctx) {
            Ok(v) => v,
            Err(err_res) => return err_res,
        };
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "launch".to_string());
    let node_id = extract_node_id_arg(&args);

    if matches!(
        ctx.bot_access_level,
        Some(fabushi_harness::security::BotAccessLevel::Ask)
    ) {
        let detailed = super::security::DetailedRiskAssessment {
            assessment: super::security::RiskAssessment::Caution,
            rule_id: Some("caution_computer_app_lifecycle".to_string()),
            category: Some("computer_use".to_string()),
            reason: Some(format!(
                "Application lifecycle action '{action}' requires approval in Ask mode"
            )),
        };
        match super::approval_gate::require_live_tool_approval(
            "computer_launch_app",
            &format!("{action}: {}", args),
            &detailed,
            None,
            ctx,
        )
        .await
        {
            Ok(Some(prompt_res)) => return prompt_res,
            Ok(None) => {}
            Err(denied) => return HermesToolResult::err("computer_launch_app", denied),
        }
    }

    match action.as_str() {
        "launch" | "open" => {
            let Some(target) = args
                .get("target")
                .or_else(|| args.get("app"))
                .or_else(|| args.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
            else {
                return HermesToolResult::err(
                    "computer_launch_app",
                    "Missing required 'target' application name or bundle ID",
                );
            };
            let launch_args: Vec<String> = args
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let launch_urls: Vec<String> = args
                .get("urls")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            match CuaExecutor::launch_app_via_provider(
                provider.as_ref(),
                user_id,
                bot_id,
                node_id,
                target,
                launch_args,
                launch_urls,
            )
            .await
            {
                Ok(out) => cua_json_output_to_tool_result("computer_launch_app", "app", out),
                Err(err) => build_cua_error_result("computer_launch_app", &err.to_string()),
            }
        }
        "kill" | "quit" | "terminate" => {
            let pid = args
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&p| p > 0);
            let bundle_id = args
                .get("bundle_id")
                .or_else(|| args.get("target"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            match CuaExecutor::kill_app_via_provider(
                provider.as_ref(),
                user_id,
                bot_id,
                node_id,
                pid,
                bundle_id,
            )
            .await
            {
                Ok(out) => cua_json_output_to_tool_result("computer_launch_app", "app", out),
                Err(err) => build_cua_error_result("computer_launch_app", &err.to_string()),
            }
        }
        other => HermesToolResult::err(
            "computer_launch_app",
            format!("Unsupported action '{other}'; expected 'launch' or 'kill'"),
        ),
    }
}

async fn tool_computer_invoke_menu(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let args = sanitize_cua_tool_args(&raw_args);
    let (provider, user_id, bot_id) =
        match require_computer_provider_and_user("computer_invoke_menu", ctx) {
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
            "computer_invoke_menu",
            "Missing required positive integer 'pid' parameter",
        );
    };
    let window_id = args.get("window_id").and_then(Value::as_u64);
    let path: Vec<String> = args
        .get("path")
        .or_else(|| args.get("menu_path"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    if path.is_empty() {
        return HermesToolResult::err(
            "computer_invoke_menu",
            "Missing required non-empty 'path' string array (e.g. [\"File\", \"Save\"])",
        );
    }
    let delivery = match parse_cua_delivery_arg(
        &args,
        &ActionTarget::Window {
            pid,
            window_id: window_id.unwrap_or(0),
        },
    ) {
        Ok(d) => d,
        Err(msg) => return HermesToolResult::err("computer_invoke_menu", msg),
    };
    let node_id = extract_node_id_arg(&args);

    match CuaExecutor::invoke_menu_via_provider(
        provider.as_ref(),
        user_id,
        bot_id,
        node_id,
        ctx.session_id.clone(),
        pid,
        window_id,
        path,
        delivery,
    )
    .await
    {
        Ok(out) => {
            emit_cua_stream_opened_and_frame(
                ctx,
                &out.node_id,
                &StreamTargetKind::Window {
                    pid,
                    window_id: window_id.unwrap_or(0),
                    app_name: String::new(),
                    title: String::new(),
                },
                out.frame_data_url.as_deref(),
                None,
                None,
            );
            cua_json_output_to_tool_result("computer_invoke_menu", "menu", out)
        }
        Err(err) => build_cua_error_result("computer_invoke_menu", &err.to_string()),
    }
}

fn flatten_flow_ops_to_steps(ops: &[CuaFlowOp], out: &mut Vec<CuaBatchStep>) {
    for op in ops {
        match op {
            CuaFlowOp::Step { step } => {
                let mut cloned = step.clone();
                if cloned.raw_args.is_none() {
                    cloned.raw_args = serde_json::to_value(step).ok();
                }
                out.push(cloned);
            }
            CuaFlowOp::Repeat { count, ops: inner } => {
                for _ in 0..*count {
                    flatten_flow_ops_to_steps(inner, out);
                }
            }
            CuaFlowOp::IfLastEffect { then_ops, .. } => {
                flatten_flow_ops_to_steps(then_ops, out);
            }
        }
    }
}

fn is_explicit_window_activation_step(planned: &PlannedBatchStep) -> bool {
    match planned.action.as_str() {
        "activate" | "focus_window" | "raise" => true,
        "window_manage" => {
            let op = planned
                .step
                .raw_args
                .as_ref()
                .and_then(|v| v.get("op").or_else(|| v.get("window_op")))
                .and_then(Value::as_str)
                .unwrap_or("activate");
            matches!(
                op.trim().to_ascii_lowercase().as_str(),
                "activate" | "focus" | "raise"
            )
        }
        _ => false,
    }
}

/// Identifies a single `ActionTarget::Window { pid, window_id }` in a multi-step batch that runs
/// a focus-setting step (`click` / `Cmd+F` / `hotkey` / `focus`) followed by keyboard input
/// (`type` / `key` / `hotkey` / `focus_and_type`) without any step explicitly demanding strict
/// `Background` delivery.
///
/// Pre-activating that window ONCE before Step 0 keeps `prior_pid == target_pid` across every
/// step in the batch so `FocusGuard` NEVER snaps focus back to Fabushi between `click`/`Cmd+F`
/// and `type` (which previously blurred/closed WeChat & Qt search boxes mid-batch!).
fn batch_window_needing_contiguous_focus(steps: &[PlannedBatchStep]) -> Option<(u32, u64)> {
    let mut candidate: Option<(u32, u64)> = None;
    let mut saw_focus_primer = false;
    let mut saw_subsequent_keyboard = false;

    for s in steps {
        if s.action == "wait" {
            continue;
        }
        let ActionTarget::Window { pid, window_id } = s.target else {
            continue;
        };
        if s.delivery == InputDeliveryMode::Background {
            return None;
        }
        if let Some((cpid, cwid)) = candidate {
            if cpid != pid || cwid != window_id {
                continue;
            }
        } else {
            candidate = Some((pid, window_id));
        }

        let act = s.action.as_str();
        let is_keyboard = matches!(
            act,
            "type" | "type_string" | "text" | "key" | "key_press" | "press" | "hotkey" | "focus_and_type"
        );
        let is_focus_primer = matches!(
            act,
            "click"
                | "left_click"
                | "double_click"
                | "triple_click"
                | "focus"
                | "hotkey"
                | "key"
                | "key_press"
                | "press"
                | "focus_and_type"
                | "activate"
                | "focus_window"
                | "raise"
        );
        if saw_focus_primer && is_keyboard {
            saw_subsequent_keyboard = true;
        }
        if is_focus_primer {
            saw_focus_primer = true;
        }
    }

    if saw_subsequent_keyboard {
        candidate
    } else {
        None
    }
}

/// Filters `detect_mid_batch_focus_or_dialog_shift` output so routine background execution,
/// intentional `FocusGuard` focus restoration, or Fabushi itself holding foreground focus NEVER
/// cause false-positive `FocusShifted` batch aborts, while genuine unexpected modals
/// (`DialogOpened`) and third-party foreground hijacks (e.g. 1Password/system auth) still stop.
#[allow(clippy::too_many_arguments)]
fn filter_mid_batch_interrupt(
    raw_shift: Option<CuaBatchInterruptReason>,
    after_windows: &[WindowInfoDto],
    initial_focused_window: Option<(u32, u64)>,
    target_expected_foreground: bool,
    step_delivered_background: bool,
    step_focus_restored: bool,
    self_pid: u32,
) -> Option<CuaBatchInterruptReason> {
    match raw_shift? {
        dialog @ CuaBatchInterruptReason::DialogOpened { .. } => Some(dialog),
        shift @ CuaBatchInterruptReason::FocusShifted { to_window_id, .. } => {
            if !target_expected_foreground || step_delivered_background || step_focus_restored {
                return None;
            }
            let focused_pid = after_windows
                .iter()
                .find(|w| w.window_id == to_window_id)
                .map(|w| w.pid);
            if focused_pid == Some(self_pid) {
                return None;
            }
            if initial_focused_window.is_some_and(|(_, init_wid)| init_wid == to_window_id) {
                return None;
            }
            Some(shift)
        }
        other => Some(other),
    }
}

async fn tool_computer_run_steps(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let args = sanitize_cua_tool_args(&raw_args);
    let (provider, user_id, bot_id) =
        match require_computer_provider_and_user("computer_run_steps", ctx) {
            Ok(v) => v,
            Err(err_res) => return err_res,
        };

    let mut parsed_steps = Vec::new();
    if let Some(raw_steps) = args.get("steps").and_then(Value::as_array) {
        parsed_steps.reserve(raw_steps.len());
        for (idx, item) in raw_steps.iter().enumerate() {
            let mut step: CuaBatchStep = match serde_json::from_value(item.clone()) {
                Ok(s) => s,
                Err(err) => {
                    return HermesToolResult::err(
                        "computer_run_steps",
                        format!("Invalid step #{idx}: {err}"),
                    );
                }
            };
            step.raw_args = Some(item.clone());
            parsed_steps.push(step);
        }
    } else if let Some(raw_flow) = args.get("flow") {
        let flow_ops: Vec<CuaFlowOp> = match serde_json::from_value(raw_flow.clone()) {
            Ok(ops) => ops,
            Err(err) => {
                return HermesToolResult::err(
                    "computer_run_steps",
                    format!("Invalid 'flow' operations: {err}"),
                );
            }
        };
        let runner = CuaScriptFlowRunner::default();
        if let Err(err) = runner.validate_ops(&flow_ops) {
            return build_cua_error_result("computer_run_steps", &err.to_string());
        }
        flatten_flow_ops_to_steps(&flow_ops, &mut parsed_steps);
    } else {
        return HermesToolResult::err(
            "computer_run_steps",
            "Missing required 'steps' array (1..=64 actions) or bounded 'flow' operations",
        );
    }

    let default_target = if args.get("target").is_some_and(|v| !v.is_null())
        || args.get("pid").is_some_and(|v| !v.is_null())
    {
        match parse_cua_target_arg(&args) {
            Ok(t) => Some(t),
            Err(msg) => return HermesToolResult::err("computer_run_steps", msg),
        }
    } else {
        None
    };
    let default_delivery = match parse_cua_delivery_arg(
        &args,
        default_target
            .as_ref()
            .unwrap_or(&ActionTarget::default()),
    ) {
        Ok(d) => Some(d),
        Err(msg) => return HermesToolResult::err("computer_run_steps", msg),
    };
    let observe: Option<CuaBatchObserveConfig> = match args.get("observe") {
        None | Some(Value::Null) => None,
        Some(v) => match serde_json::from_value(v.clone()) {
            Ok(cfg) => Some(cfg),
            Err(err) => {
                return HermesToolResult::err(
                    "computer_run_steps",
                    format!("Invalid 'observe' config: {err}"),
                );
            }
        },
    };
    let batch_req = CuaBatchRequest {
        session_id: ctx.session_id.clone(),
        target: default_target.clone(),
        delivery: default_delivery,
        steps: parsed_steps,
        observe,
        stop_on_first_failure: args
            .get("stop_on_first_failure")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        auto_heal_stale_token: args
            .get("auto_heal_stale_token")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        detect_focus_or_dialog_shift: args
            .get("detect_focus_or_dialog_shift")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    };
    let plan = match CuaBatchExecutionPlan::compile(&batch_req) {
        Ok(p) => p,
        Err(err) => return build_cua_error_result("computer_run_steps", &err.to_string()),
    };

    let obs_img_tokens = if plan.observe.as_ref().is_some_and(|o| {
        o.include_screenshot != Some(false) && o.capture_mode != Some(WindowCaptureMode::Ax)
    }) {
        CuaTrajectoryBudgetGuard::estimate_image_tokens(1280, 720)
    } else {
        0
    };
    if let Err(budget_err) = check_cua_session_budget(
        "computer_run_steps",
        ctx,
        plan.steps.len() as u32,
        obs_img_tokens,
    ) {
        return budget_err;
    }

    if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
        coord.batch_nudge_tracker().record_batch_call(&ctx.session_id);
    }

    let (lease, generation) = {
        let Ok(broker) = ctx.computer_broker.lock() else {
            return HermesToolResult::err("computer_run_steps", "ComputerLeaseBroker lock poisoned");
        };
        let Some(lease) = broker.active_lease().cloned() else {
            return HermesToolResult::err(
                "computer_run_steps",
                "No active ComputerControlLease; call computer_use(action='acquire_lease') first",
            );
        };
        (lease, broker.current_generation())
    };
    if let Err(err) = CuaExecutor::validate_fenced_lease(&lease, generation) {
        return HermesToolResult::err("computer_run_steps", err.to_string());
    }

    if matches!(
        ctx.bot_access_level,
        Some(fabushi_harness::security::BotAccessLevel::Ask)
    ) {
        let summary = format!(
            "computer_run_steps({} steps): {}",
            plan.steps.len(),
            plan.steps
                .iter()
                .map(|s| s.action.as_str())
                .collect::<Vec<_>>()
                .join(" -> ")
        );
        let detailed = super::security::DetailedRiskAssessment {
            assessment: super::security::RiskAssessment::Caution,
            rule_id: Some("caution_computer_run_steps".to_string()),
            category: Some("computer_use".to_string()),
            reason: Some("Multi-step desktop GUI batch requires approval in Ask mode".into()),
        };
        match super::approval_gate::require_live_tool_approval(
            "computer_run_steps",
            &summary,
            &detailed,
            None,
            ctx,
        )
        .await
        {
            Ok(Some(prompt_res)) => return prompt_res,
            Ok(None) => {}
            Err(denied) => return HermesToolResult::err("computer_run_steps", denied),
        }
    }

    let explicit_node = extract_node_id_arg(&args);
    let resolved_node = if explicit_node.is_some() {
        explicit_node
    } else {
        provider
            .list_computers(user_id, bot_id)
            .await
            .ok()
            .and_then(|nodes| {
                super::toolsets::select_default_computer_node(&nodes).map(|n| n.node_id.clone())
            })
    };
    let node_label = resolved_node
        .clone()
        .unwrap_or_else(|| lease.target_device_id.clone());
    let bound_chat_id = ctx.chat_id.and_then(|id| u64::try_from(id).ok());

    let primary_window_target = plan.steps.iter().find_map(|s| match s.target {
        ActionTarget::Window { pid, window_id } => Some((pid, window_id)),
        ActionTarget::Desktop { .. } => None,
    });
    let (initial_window_ids, initial_focused_window): (Option<Vec<u64>>, Option<(u32, u64)>) =
        if plan.detect_focus_or_dialog_shift {
            if let Some((pid, _)) = primary_window_target {
                match CuaExecutor::list_windows_via_provider(
                    provider.as_ref(),
                    user_id,
                    bot_id,
                    resolved_node.clone(),
                    None,
                )
                .await
                {
                    Ok(out) if out.ok => serde_json::from_str::<Vec<WindowInfoDto>>(&out.stdout)
                        .ok()
                        .map(|wins| {
                            let focused = wins
                                .iter()
                                .find(|w| w.focused && !w.minimized)
                                .map(|w| (w.pid, w.window_id));
                            let ids = wins
                                .into_iter()
                                .filter(|w| w.pid == pid)
                                .map(|w| w.window_id)
                                .collect();
                            (Some(ids), focused)
                        })
                        .unwrap_or((None, None)),
                    _ => (None, None),
                }
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };

    let mut target_expected_foreground = primary_window_target
        .zip(initial_focused_window)
        .is_some_and(|((pid, _), (fp, _))| fp == pid);

    // Pre-activate once before a multi-step focus-primer -> keyboard batch (e.g. click/Cmd+F ->
    // type -> Return) so FocusGuard sees `prior_pid == target_pid` and NEVER snaps focus back to
    // Fabushi between steps (which would blur/close WeChat/Qt/Electron search popovers).
    let mut contiguous_focus_active: Option<(u32, u64)> = None;
    if let Some((fpid, fwid)) = batch_window_needing_contiguous_focus(&plan.steps) {
        let already_activates_first = plan
            .steps
            .iter()
            .find(|s| s.action != "wait")
            .is_some_and(is_explicit_window_activation_step);
        if already_activates_first {
            contiguous_focus_active = Some((fpid, fwid));
        } else {
            let activate_req = TargetedCuaRequest {
                session_id: ctx.session_id.clone(),
                target: ActionTarget::Window {
                    pid: fpid,
                    window_id: fwid,
                },
                delivery: InputDeliveryMode::Foreground,
                action: "activate".to_string(),
                element_token: None,
                x: None,
                y: None,
                end_x: None,
                end_y: None,
                scroll_x: None,
                scroll_y: None,
                text: None,
                key: None,
                modifiers: Vec::new(),
                expected_frame_id: None,
            };
            let activate_opts = TargetedCuaV2Options {
                som_id: None,
                capture_id: None,
                coord_space: None,
                include_post_screenshot: Some(false),
                rich_action: None,
                button: None,
            };
            match CuaExecutor::execute_targeted_action_with_options_via_provider(
                &activate_req,
                &activate_opts,
                &lease,
                generation,
                provider.as_ref(),
                user_id,
                bot_id,
                resolved_node.clone(),
            )
            .await
            {
                Ok(out) if out.ok => {
                    contiguous_focus_active = Some((fpid, fwid));
                    target_expected_foreground = true;
                }
                Ok(out) => {
                    let err_low = out.stderr.to_ascii_lowercase();
                    if err_low.contains("preempted") || err_low.contains("focus_activation_failed")
                    {
                        return build_cua_error_result("computer_run_steps", &out.stderr);
                    }
                }
                Err(err) => {
                    let err_str = err.to_string();
                    let err_low = err_str.to_ascii_lowercase();
                    if err_low.contains("preempted") || err_low.contains("focus_activation_failed")
                    {
                        return build_cua_error_result("computer_run_steps", &err_str);
                    }
                }
            }
        }
    }

    let explicit_bounds = parse_bounds_from_args(&args);
    let batch_started = std::time::Instant::now();
    let mut outcomes = Vec::with_capacity(plan.steps.len());
    let mut interrupted_by: Option<CuaBatchInterruptReason> = None;

    for (idx, planned) in plan.steps.iter().enumerate() {
        let step_started = std::time::Instant::now();
        let step = &planned.step;
        let stream_target = action_target_to_stream_target(&planned.target, &args);
        let effective_delivery = match (&planned.target, contiguous_focus_active) {
            (ActionTarget::Window { pid, window_id }, Some((fpid, fwid)))
                if *pid == fpid
                    && *window_id == fwid
                    && planned.delivery == InputDeliveryMode::Auto =>
            {
                InputDeliveryMode::Foreground
            }
            _ => planned.delivery,
        };

        if planned.action == "wait" {
            let ms = step.wait_ms.unwrap_or(200).min(10_000);
            tokio::time::sleep(std::time::Duration::from_millis(ms as u64)).await;
            outcomes.push(CuaBatchStepOutcome {
                step_index: idx,
                action: "wait".to_string(),
                ok: true,
                effect: CuaActionEffect::Confirmed,
                healed_element_token: None,
                refusal_code: None,
                hint: None,
                next_call: None,
                error: None,
                duration_ms: step_started.elapsed().as_millis() as u64,
                data: Some(json!({ "waited_ms": ms })),
            });
            continue;
        }

        if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
            let step_shortcut = format_fusion_shortcut(step.key.as_deref(), &step.modifiers);
            let step_point = step.x.zip(step.y).map(|(x, y)| (f64::from(x), f64::from(y)));
            let step_now_ms = Utc::now().timestamp_millis().max(0) as u64;
            let preflight = CuaExecutor::fusion_preflight_tool_call(
                coord,
                FusionPreflightInput {
                    session_id: &ctx.session_id,
                    tool_name: "computer_run_steps",
                    verb: Some(planned.action.as_str()),
                    text_payload: step.text.as_deref(),
                    shortcut: step_shortcut.as_deref(),
                    target_point: step_point,
                    target_element_label: step.expected_label.as_deref(),
                    llm_risk_score: None,
                    action_signature: None,
                    ring_changes: None,
                    now_ms: step_now_ms,
                    os: None,
                },
            );
            match preflight.decision {
                CuaFusionPreflightDecision::Allow => {}
                CuaFusionPreflightDecision::Refuse {
                    code,
                    message,
                    abort_turn,
                } => {
                    let formatted = format!("[{code}] {message}");
                    let (_, refusal) = format_cua_refusal_for_llm(&formatted);
                    outcomes.push(CuaBatchStepOutcome {
                        step_index: idx,
                        action: planned.action.clone(),
                        ok: false,
                        effect: CuaActionEffect::Refused,
                        healed_element_token: None,
                        refusal_code: Some(code),
                        hint: refusal.map(|r| r.guidance),
                        next_call: None,
                        error: Some(formatted),
                        duration_ms: step_started.elapsed().as_millis() as u64,
                        data: Some(json!({ "abort_turn": abort_turn })),
                    });
                    if abort_turn || plan.stop_on_first_failure {
                        interrupted_by = Some(CuaBatchInterruptReason::StepFailed);
                        break;
                    }
                    continue;
                }
                CuaFusionPreflightDecision::RequireConfirmation {
                    reason,
                    target_description,
                    ..
                } => {
                    let summary = format!(
                        "computer_run_steps[{}]({} -> {}): {}",
                        idx, planned.action, target_description, reason
                    );
                    let detailed = super::security::DetailedRiskAssessment {
                        assessment: super::security::RiskAssessment::Caution,
                        rule_id: Some("cua_safety_floor_confirm".to_string()),
                        category: Some("computer_use".to_string()),
                        reason: Some(reason.clone()),
                    };
                    match super::approval_gate::require_live_tool_approval(
                        "computer_run_steps",
                        &summary,
                        &detailed,
                        None,
                        ctx,
                    )
                    .await
                    {
                        Ok(Some(prompt_res)) => return prompt_res,
                        Ok(None) => {}
                        Err(denied) => {
                            outcomes.push(CuaBatchStepOutcome {
                                step_index: idx,
                                action: planned.action.clone(),
                                ok: false,
                                effect: CuaActionEffect::Refused,
                                healed_element_token: None,
                                refusal_code: Some("confirmation_denied".to_string()),
                                hint: Some(reason),
                                next_call: None,
                                error: Some(denied),
                                duration_ms: step_started.elapsed().as_millis() as u64,
                                data: None,
                            });
                            interrupted_by = Some(CuaBatchInterruptReason::StepFailed);
                            break;
                        }
                    }
                }
            }
        }

        if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
            coord.emit_stream_opened(
                ctx.session_id.clone(),
                bound_chat_id,
                node_label.clone(),
                stream_target.clone(),
                None,
                WindowStreamMode::Watch,
                Some("native".to_string()),
            );
            if let (Some(cx), Some(cy)) = (step.x, step.y) {
                coord.emit_agent_cursor_moved(
                    ctx.session_id.clone(),
                    bound_chat_id,
                    node_label.clone(),
                    stream_target.clone(),
                    build_agent_cursor_presence(
                        ctx,
                        cx,
                        cy,
                        &planned.action,
                        effective_delivery,
                        &stream_target,
                        step.key.as_deref(),
                        &step.modifiers,
                        explicit_bounds,
                    ),
                );
            }
        }

        let active_token = step.element_token.clone();
        let mut healed_token: Option<String> = None;
        let rich_action = step
            .rich_action
            .clone()
            .or_else(|| {
                step.raw_args
                    .as_ref()
                    .and_then(|v| build_rich_action_from_args(&planned.action, v))
            })
            .or_else(|| {
                if planned.action == "focus_and_type" {
                    let (Some(x), Some(y)) = (step.x, step.y) else {
                        return None;
                    };
                    Some(RichCuaAction::FocusAndType {
                        x,
                        y,
                        text: step.text.clone().unwrap_or_default(),
                        replace: step
                            .raw_args
                            .as_ref()
                            .and_then(|v| v.get("replace"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        submit_enter: step
                            .raw_args
                            .as_ref()
                            .and_then(|v| v.get("submit_enter"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    })
                } else {
                    None
                }
            });

        let attempt_exec = |token_opt: Option<String>| {
            let targeted_req = TargetedCuaRequest {
                session_id: ctx.session_id.clone(),
                target: planned.target.clone(),
                delivery: effective_delivery,
                action: planned.action.clone(),
                element_token: token_opt,
                x: step.x,
                y: step.y,
                end_x: step.end_x,
                end_y: step.end_y,
                scroll_x: step.scroll_x,
                scroll_y: step.scroll_y,
                text: step.text.clone(),
                key: step.key.clone(),
                modifiers: step.modifiers.clone(),
                expected_frame_id: step.expected_frame_id,
            };
            let v2_opts = TargetedCuaV2Options {
                som_id: step.som_id,
                capture_id: step.capture_id.clone(),
                coord_space: step.coord_space.clone(),
                include_post_screenshot: step.include_post_screenshot.or(Some(false)),
                rich_action: rich_action.clone(),
                button: step.button.clone(),
            };
            (targeted_req, v2_opts)
        };

        let raw_step_val = step.raw_args.as_ref();
        let (step_pid_opt, step_wid_opt) = match planned.target {
            ActionTarget::Window { pid, window_id } => (Some(pid), Some(window_id)),
            ActionTarget::Desktop { .. } => (
                raw_step_val
                    .and_then(|v| v.get("pid"))
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok()),
                raw_step_val
                    .and_then(|v| v.get("window_id"))
                    .and_then(Value::as_u64),
            ),
        };
        let mut exec_res = match planned.action.as_str() {
            "invoke_menu" => {
                let path: Vec<String> = raw_step_val
                    .and_then(|v| v.get("path").or_else(|| v.get("menu_path")))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                CuaExecutor::invoke_menu_via_provider(
                    provider.as_ref(),
                    user_id,
                    bot_id,
                    resolved_node.clone(),
                    ctx.session_id.clone(),
                    step_pid_opt.unwrap_or(0),
                    step_wid_opt,
                    path,
                    planned.delivery,
                )
                .await
            }
            "window_manage" => {
                let wop = raw_step_val
                    .and_then(|v| v.get("op").or_else(|| v.get("window_op")))
                    .and_then(Value::as_str)
                    .unwrap_or("activate")
                    .to_string();
                let w = raw_step_val
                    .and_then(|v| v.get("width"))
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok());
                let h = raw_step_val
                    .and_then(|v| v.get("height"))
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok());
                CuaExecutor::window_manage_via_provider(
                    provider.as_ref(),
                    user_id,
                    bot_id,
                    resolved_node.clone(),
                    ctx.session_id.clone(),
                    step_pid_opt.unwrap_or(0),
                    step_wid_opt.unwrap_or(0),
                    wop,
                    step.x,
                    step.y,
                    w,
                    h,
                )
                .await
            }
            "launch_app" => {
                let target_app = raw_step_val
                    .and_then(|v| {
                        v.get("target_app")
                            .or_else(|| v.get("app"))
                            .or_else(|| v.get("target").filter(|t| t.is_string()))
                    })
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let launch_args: Vec<String> = raw_step_val
                    .and_then(|v| v.get("args").or_else(|| v.get("launch_args")))
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(ToString::to_string).collect())
                    .unwrap_or_default();
                let launch_urls: Vec<String> = raw_step_val
                    .and_then(|v| v.get("urls").or_else(|| v.get("launch_urls")))
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(ToString::to_string).collect())
                    .unwrap_or_default();
                CuaExecutor::launch_app_via_provider(
                    provider.as_ref(),
                    user_id,
                    bot_id,
                    resolved_node.clone(),
                    target_app,
                    launch_args,
                    launch_urls,
                )
                .await
            }
            "kill_app" => {
                let bundle_id = raw_step_val
                    .and_then(|v| v.get("bundle_id"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                CuaExecutor::kill_app_via_provider(
                    provider.as_ref(),
                    user_id,
                    bot_id,
                    resolved_node.clone(),
                    step_pid_opt,
                    bundle_id,
                )
                .await
            }
            "clipboard_read" => {
                let include_text = raw_step_val
                    .and_then(|v| v.get("include_text"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                CuaExecutor::clipboard_read_via_provider(
                    provider.as_ref(),
                    user_id,
                    bot_id,
                    resolved_node.clone(),
                    include_text,
                )
                .await
            }
            "clipboard_write" => {
                let image_path = raw_step_val
                    .and_then(|v| v.get("image_path"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let file_path = raw_step_val
                    .and_then(|v| v.get("file_path"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                CuaExecutor::clipboard_write_via_provider(
                    provider.as_ref(),
                    user_id,
                    bot_id,
                    resolved_node.clone(),
                    step.text.clone(),
                    image_path,
                    file_path,
                )
                .await
            }
            _ => {
                let (t_req, v2_opts) = attempt_exec(active_token.clone());
                CuaExecutor::execute_targeted_action_with_options_via_provider(
                    &t_req,
                    &v2_opts,
                    &lease,
                    generation,
                    provider.as_ref(),
                    user_id,
                    bot_id,
                    resolved_node.clone(),
                )
                .await
            }
        };

        // 1x automatic stale-`element_token` self-heal by strictly unique (role, label) re-match.
        let is_stale_err = match &exec_res {
            Ok(out) if !out.ok => is_stale_element_token_error(&out.stderr),
            Err(err) => is_stale_element_token_error(&err.to_string()),
            _ => false,
        };
        if is_stale_err && plan.auto_heal_stale_token {
            if let (
                Some(old_tok),
                ActionTarget::Window { pid, window_id },
            ) = (active_token.as_deref(), &planned.target)
            {
                if step.expected_role.is_some() || step.expected_label.is_some() {
                    if let Ok(ax_out) = CuaExecutor::get_window_state_v2_via_provider(
                        provider.as_ref(),
                        user_id,
                        bot_id,
                        resolved_node.clone(),
                        ctx.session_id.clone(),
                        *pid,
                        Some(*window_id),
                        None,
                        Some(false),
                        Some(WindowCaptureMode::Ax),
                        None,
                        WindowStateV2Options::default(),
                    )
                    .await
                    {
                        if ax_out.ok {
                            if let Ok(snap) =
                                serde_json::from_str::<WindowStateSnapshotDto>(&ax_out.stdout)
                            {
                                if let Some(ref tree) = snap.tree {
                                    if let Some(new_tok) = find_unique_stale_token_replacement(
                                        tree,
                                        step.expected_role.as_deref(),
                                        step.expected_label.as_deref(),
                                        old_tok,
                                    ) {
                                        let (retry_req, retry_opts) =
                                            attempt_exec(Some(new_tok.clone()));
                                        healed_token = Some(new_tok);
                                        exec_res = CuaExecutor::execute_targeted_action_with_options_via_provider(
                                            &retry_req,
                                            &retry_opts,
                                            &lease,
                                            generation,
                                            provider.as_ref(),
                                            user_id,
                                            bot_id,
                                            resolved_node.clone(),
                                        )
                                        .await;
                                    } else {
                                        interrupted_by =
                                            Some(CuaBatchInterruptReason::StaleTokenUnrecoverable);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let (step_pid, step_wid) = match planned.target {
            ActionTarget::Window { pid, window_id } => (Some(pid), Some(window_id)),
            ActionTarget::Desktop { .. } => (None, None),
        };

        let outcome = match exec_res {
            Ok(out) => {
                let (w, h, stdout_url) = extract_frame_dims_from_stdout(&out.stdout);
                let frame_url = out.frame_data_url.as_deref().or(stdout_url.as_deref());
                if frame_url.is_some() {
                    emit_cua_stream_opened_and_frame(
                        ctx,
                        &out.node_id,
                        &stream_target,
                        frame_url,
                        w,
                        h,
                    );
                }
                if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
                    let _ = coord.record_trajectory_step_for_scope(
                        bound_chat_id,
                        if out.node_id.trim().is_empty() {
                            &node_label
                        } else {
                            &out.node_id
                        },
                        &stream_target.display_label(),
                        TrajectoryStepDto {
                            step_index: 0,
                            timestamp_ms: Utc::now().timestamp_millis(),
                            action_name: planned.action.clone(),
                            target_summary: stream_target.display_label(),
                            cursor_x: step.x,
                            cursor_y: step.y,
                            delivery_mode: planned.delivery,
                            before_frame_b64: None,
                            after_frame_b64: frame_url.map(ToString::to_string),
                            click_marker_frame_b64: None,
                            verify_passed: Some(out.ok),
                            verify_summary: (!out.ok && !out.stderr.trim().is_empty())
                                .then(|| redact_cloud_secrets(&out.stderr)),
                            duration_ms: step_started.elapsed().as_millis() as u64,
                        },
                    );
                }
                let parsed_data = serde_json::from_str::<Value>(&redact_cloud_secrets(&out.stdout)).ok();
                let effect = if !out.ok {
                    CuaActionEffect::Refused
                } else {
                    parsed_data
                        .as_ref()
                        .and_then(|v| v.get("effect").and_then(Value::as_str))
                        .and_then(CuaActionEffect::parse_opt)
                        .unwrap_or(CuaActionEffect::Confirmed)
                };
                let (refusal_code, hint, next_call, err_opt) = if !out.ok {
                    let safe_err = redact_cloud_secrets(&out.stderr);
                    let (_, refusal) = format_cua_refusal_for_llm(&safe_err);
                    let guidance = build_recovery_hint_and_next_call(&RecoveryHintContext {
                        tool_name: "computer_run_steps".to_string(),
                        action: planned.action.clone(),
                        effect,
                        refusal_code: refusal.as_ref().map(|r| r.code.clone()),
                        raw_error: Some(safe_err.clone()),
                        pid: step_pid,
                        window_id: step_wid,
                        delivery: Some(planned.delivery),
                        ..Default::default()
                    });
                    (
                        refusal.map(|r| r.code),
                        Some(guidance.hint),
                        guidance.next_call,
                        Some(safe_err),
                    )
                } else {
                    (None, None, None, None)
                };
                CuaBatchStepOutcome {
                    step_index: idx,
                    action: planned.action.clone(),
                    ok: out.ok,
                    effect,
                    healed_element_token: healed_token,
                    refusal_code,
                    hint,
                    next_call,
                    error: err_opt,
                    duration_ms: step_started.elapsed().as_millis() as u64,
                    data: parsed_data,
                }
            }
            Err(err) => {
                let safe_err = redact_cloud_secrets(&err.to_string());
                let (_, refusal) = format_cua_refusal_for_llm(&safe_err);
                let guidance = build_recovery_hint_and_next_call(&RecoveryHintContext {
                    tool_name: "computer_run_steps".to_string(),
                    action: planned.action.clone(),
                    effect: CuaActionEffect::Refused,
                    refusal_code: refusal.as_ref().map(|r| r.code.clone()),
                    raw_error: Some(safe_err.clone()),
                    pid: step_pid,
                    window_id: step_wid,
                    delivery: Some(planned.delivery),
                    ..Default::default()
                });
                CuaBatchStepOutcome {
                    step_index: idx,
                    action: planned.action.clone(),
                    ok: false,
                    effect: CuaActionEffect::Refused,
                    healed_element_token: healed_token,
                    refusal_code: refusal.map(|r| r.code),
                    hint: Some(guidance.hint),
                    next_call: guidance.next_call,
                    error: Some(safe_err),
                    duration_ms: step_started.elapsed().as_millis() as u64,
                    data: None,
                }
            }
        };

        let step_ok = outcome.ok;
        let step_delivered_bg = outcome
            .data
            .as_ref()
            .and_then(|v| v.get("delivered_mode"))
            .and_then(Value::as_str)
            .is_some_and(|m| m.eq_ignore_ascii_case("background"));
        let step_focus_restored = outcome
            .data
            .as_ref()
            .and_then(|v| v.get("focus_restored"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if step_ok {
            if is_explicit_window_activation_step(planned) {
                target_expected_foreground = true;
            } else if step_focus_restored {
                target_expected_foreground = false;
            }
        }
        if let Some(coord) = ctx.computer_use_coordinator.as_ref() {
            let now_f64 = Utc::now().timestamp_millis() as f64;
            let elapsed_f64 = outcome.duration_ms as f64;
            CuaExecutor::fusion_record_clocks(
                coord,
                &ctx.session_id,
                CuaClockSample {
                    cmd_id: format!("c_batch_{}_{}", idx, Utc::now().timestamp_micros()),
                    turn: 0,
                    index: idx as u32,
                    command: outcome.action.clone(),
                    frame_seq: step.expected_frame_id.unwrap_or(0),
                    line_done_ms: Some((now_f64 - elapsed_f64).max(0.0)),
                    dispatched_ms: Some(now_f64),
                    verdict: Some(if outcome.ok { "ok" } else { "error" }.to_string()),
                    error: outcome.error.clone(),
                    ..CuaClockSample::default()
                },
            );
        }
        outcomes.push(outcome);
        if !step_ok && plan.stop_on_first_failure {
            if interrupted_by.is_none() {
                interrupted_by = Some(CuaBatchInterruptReason::StepFailed);
            }
            break;
        }

        // Mid-batch dialog or focus-shift check between consecutive mutating steps.
        if step_ok
            && plan.detect_focus_or_dialog_shift
            && idx + 1 < plan.steps.len()
        {
            if let (Some(before_ids), Some((pid, wid))) =
                (&initial_window_ids, step_pid.zip(step_wid))
            {
                if let Ok(win_out) = CuaExecutor::list_windows_via_provider(
                    provider.as_ref(),
                    user_id,
                    bot_id,
                    resolved_node.clone(),
                    None,
                )
                .await
                {
                    if win_out.ok {
                        if let Ok(after_wins) =
                            serde_json::from_str::<Vec<WindowInfoDto>>(&win_out.stdout)
                        {
                            let raw_shift = detect_mid_batch_focus_or_dialog_shift(
                                pid,
                                wid,
                                before_ids,
                                &after_wins,
                            );
                            if let Some(shift) = filter_mid_batch_interrupt(
                                raw_shift,
                                &after_wins,
                                initial_focused_window,
                                target_expected_foreground,
                                step_delivered_bg,
                                step_focus_restored,
                                std::process::id(),
                            ) {
                                interrupted_by = Some(shift);
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    // Optional single trailing observation block executed once after batch finishes/stops.
    let mut trailing_observation: Option<Value> = None;
    let mut trailing_frame_url: Option<String> = None;
    if let Some(ref obs_cfg) = plan.observe {
        if let Some((pid, wid)) = primary_window_target {
            let v2_obs = WindowStateV2Options {
                since: obs_cfg.since.clone(),
                query: obs_cfg.query.clone(),
                tree_format: obs_cfg.tree_format.clone(),
                include_accessibility_tree: obs_cfg.include_accessibility_tree,
                max_image_dimension: obs_cfg.max_image_dimension,
            };
            if let Ok(obs_out) = CuaExecutor::get_window_state_v2_via_provider(
                provider.as_ref(),
                user_id,
                bot_id,
                resolved_node.clone(),
                ctx.session_id.clone(),
                pid,
                Some(wid),
                obs_cfg.max_depth,
                obs_cfg.include_screenshot,
                obs_cfg.capture_mode,
                None,
                v2_obs,
            )
            .await
            {
                if obs_out.ok {
                    let (w, h, stdout_url) = extract_frame_dims_from_stdout(&obs_out.stdout);
                    let eff_url = obs_out
                        .frame_data_url
                        .clone()
                        .or(stdout_url);
                    if let Some(ref url) = eff_url {
                        emit_cua_stream_opened_and_frame(
                            ctx,
                            &obs_out.node_id,
                            &StreamTargetKind::Window {
                                pid,
                                window_id: wid,
                                app_name: String::new(),
                                title: String::new(),
                            },
                            Some(url.as_str()),
                            w,
                            h,
                        );
                        trailing_frame_url = Some(url.clone());
                    }
                    let parsed_snap = serde_json::from_str::<Value>(&redact_cloud_secrets(&obs_out.stdout))
                        .unwrap_or_else(|_| Value::String(redact_cloud_secrets(&obs_out.stdout)));
                    trailing_observation = Some(json!({ "snapshot": parsed_snap }));
                }
            }
        }
    }

    let (prim_pid, prim_wid) = match primary_window_target {
        Some((p, w)) => (Some(p), Some(w)),
        None => (None, None),
    };
    let batch_result = CuaBatchResult::finalize(
        plan.steps.len(),
        outcomes,
        interrupted_by,
        trailing_observation,
        batch_started.elapsed().as_millis() as u64,
        prim_pid,
        prim_wid,
    );
    let mut structured = serde_json::to_value(&batch_result).unwrap_or_else(|_| json!({}));
    if let (Some(url), Some(map)) = (trailing_frame_url, structured.as_object_mut()) {
        map.insert("frame_data_url".into(), json!(url));
    }
    let (mut text_payload, has_screenshot) = strip_frame_data_url_for_text_output(&structured);
    if has_screenshot {
        if let Some(map) = text_payload.as_object_mut() {
            map.insert("screenshot_attached".into(), json!(true));
        }
    }
    if batch_result.ok {
        HermesToolResult::ok("computer_run_steps", text_payload.to_string(), Some(structured))
    } else {
        let mut res = HermesToolResult::err(
            "computer_run_steps",
            batch_result
                .hint
                .clone()
                .unwrap_or_else(|| "Batch stopped before completing all steps".to_string()),
        );
        res.output = text_payload.to_string();
        res.structured = Some(structured);
        res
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

fn format_fusion_shortcut(key: Option<&str>, modifiers: &[String]) -> Option<String> {
    let key_trimmed = key.map(str::trim).filter(|s| !s.is_empty());
    let mut parts: Vec<&str> = modifiers
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(k) = key_trimmed {
        if parts.is_empty() {
            return Some(k.to_string());
        }
        parts.push(k);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("+"))
    }
}

fn format_fusion_shortcut_from_args(args: &Value) -> Option<String> {
    let key = args.get("key").and_then(Value::as_str);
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
    format_fusion_shortcut(key, &modifiers)
}

async fn tool_computer_mode(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let coord = resolve_cua_coordinator(ctx);
    let include_clocks = raw_args
        .get("include_clocks")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || raw_args
            .get("action")
            .and_then(Value::as_str)
            .is_some_and(|a| a.trim().eq_ignore_ascii_case("clocks"));

    match CuaExecutor::fusion_update_mode(&coord, &ctx.session_id, &raw_args) {
        Ok(snap) => {
            if let (Some(provider), Some(user_id)) = (ctx.computer_provider.as_ref(), ctx.user_id) {
                let bot_id = ctx.bot_id.and_then(|id| u64::try_from(id).ok());
                let payload_json = serde_json::to_string(&snap).ok();
                let _ = provider
                    .execute_on_computer(
                        user_id,
                        AgentComputerExecInput {
                            node_id: extract_node_id_arg(&raw_args),
                            caller_bot_id: bot_id,
                            op: "computer_mode".to_string(),
                            content: payload_json,
                            session_id: Some(ctx.session_id.clone()),
                            ..AgentComputerExecInput::default()
                        },
                    )
                    .await;
            }
            let payload = CuaExecutor::fusion_state_snapshot(&coord, &ctx.session_id, include_clocks);
            HermesToolResult::ok(
                "computer_mode",
                redact_cloud_secrets(&payload.to_string()),
                Some(payload),
            )
        }
        Err(err) => build_cua_error_result("computer_mode", &err.to_string()),
    }
}

async fn tool_computer_annotate(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let coord = resolve_cua_coordinator(ctx);
    let now_ms = Utc::now().timestamp_millis().max(0) as u64;
    let res = CuaExecutor::fusion_execute_annotate(&coord, &ctx.session_id, &raw_args, now_ms);

    if res.ok {
        if let (Some(provider), Some(user_id)) = (ctx.computer_provider.as_ref(), ctx.user_id) {
            let bot_id = ctx.bot_id.and_then(|id| u64::try_from(id).ok());
            let payload_json = serde_json::to_string(&res).ok();
            let _ = provider
                .execute_on_computer(
                    user_id,
                    AgentComputerExecInput {
                        node_id: extract_node_id_arg(&raw_args),
                        caller_bot_id: bot_id,
                        op: "computer_annotate".to_string(),
                        command: raw_args
                            .get("command")
                            .and_then(Value::as_str)
                            .map(ToString::to_string),
                        content: payload_json,
                        session_id: Some(ctx.session_id.clone()),
                        ..AgentComputerExecInput::default()
                    },
                )
                .await;
        }
    }

    let payload = serde_json::to_value(&res).unwrap_or_else(|_| json!({ "ok": res.ok }));
    HermesToolResult::ok(
        "computer_annotate",
        redact_cloud_secrets(&payload.to_string()),
        Some(payload),
    )
}

async fn tool_computer_instant(raw_args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let args = sanitize_cua_tool_args(&raw_args);
    let Some(raw_text) = args
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HermesToolResult::err("computer_instant", "Missing required 'text' parameter");
    };

    let pointer = args
        .get("pointer_x")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .zip(
            args.get("pointer_y")
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok()),
        )
        .map(|(x, y)| InstantPointer { x, y });
    let frame = InstantFrameSize {
        width: args
            .get("frame_width")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(1280),
        height: args
            .get("frame_height")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(800),
    };
    let os_hint = args.get("os").and_then(Value::as_str);
    let now_ms = Utc::now().timestamp_millis().max(0) as u64;

    let coord = resolve_cua_coordinator(ctx);
    let instant = CuaExecutor::fusion_try_instant(
        &coord,
        &ctx.session_id,
        raw_text,
        os_hint,
        pointer,
        frame,
        now_ms,
    );

    if instant.stop_requested {
        let generation = ctx
            .computer_broker
            .lock()
            .map(|mut b| b.emergency_takeover())
            .unwrap_or(0);
        let bound_chat_id = ctx.chat_id.and_then(|id| u64::try_from(id).ok());
        coord.emit_takeover_state_changed(
            ctx.session_id.clone(),
            bound_chat_id,
            "local:desktop",
            StreamTargetKind::Desktop { display_id: None },
            TakeoverController::User,
        );
        let payload = json!({
            "stop_requested": true,
            "matched": true,
            "cleaned_text": instant.cleaned_text,
            "generation": generation,
            "mode": instant.mode.as_str(),
        });
        return HermesToolResult::ok("computer_instant", payload.to_string(), Some(payload));
    }

    if !instant.matched {
        let payload = json!({
            "stop_requested": false,
            "matched": false,
            "route_to_llm": true,
            "cleaned_text": instant.cleaned_text,
            "mode": instant.mode.as_str(),
        });
        return HermesToolResult::ok("computer_instant", payload.to_string(), Some(payload));
    }

    match instant.preflight.as_ref() {
        Some(CuaFusionPreflightDecision::Refuse { code, message, .. }) => {
            return build_cua_error_result("computer_instant", &format!("[{code}] {message}"));
        }
        Some(CuaFusionPreflightDecision::RequireConfirmation {
            reason,
            target_description,
            ..
        }) => {
            let summary = format!("computer_instant({target_description}): {reason}");
            let detailed = super::security::DetailedRiskAssessment {
                assessment: super::security::RiskAssessment::Caution,
                rule_id: Some("cua_instant_safety_floor_confirm".to_string()),
                category: Some("computer_use".to_string()),
                reason: Some(reason.clone()),
            };
            match super::approval_gate::require_live_tool_approval(
                "computer_instant",
                &summary,
                &detailed,
                None,
                ctx,
            )
            .await
            {
                Ok(Some(prompt_res)) => return prompt_res,
                Ok(None) => {}
                Err(denied) => return HermesToolResult::err("computer_instant", denied),
            }
        }
        _ => {}
    }

    let plan = instant.plan.expect("matched instant has plan");
    if instant.mode.is_read_only() {
        let payload = json!({
            "stop_requested": false,
            "matched": true,
            "executed": false,
            "dry_run": true,
            "mode": instant.mode.as_str(),
            "summary": plan.summary,
            "command_lines": plan.command_lines,
            "requires_pointer": plan.requires_pointer,
        });
        return HermesToolResult::ok("computer_instant", payload.to_string(), Some(payload));
    }

    let mut provider_output: Option<Value> = None;
    if let (Some(provider), Some(user_id)) = (ctx.computer_provider.as_ref(), ctx.user_id) {
        let bot_id = ctx.bot_id.and_then(|id| u64::try_from(id).ok());
        let node_id = extract_node_id_arg(&args);
        let exec_input = match &plan.kind {
            InstantIntentKind::Scroll { dx, dy, .. }
            | InstantIntentKind::RepeatScroll { dx, dy, .. } => AgentComputerExecInput {
                node_id,
                caller_bot_id: bot_id,
                op: "computer_instant".to_string(),
                command: plan.command_lines.first().cloned(),
                x: pointer.map(|p| p.x),
                y: pointer.map(|p| p.y),
                scroll_x: Some(*dx),
                scroll_y: Some(*dy),
                session_id: Some(ctx.session_id.clone()),
                ..AgentComputerExecInput::default()
            },
            InstantIntentKind::Press { keys } => AgentComputerExecInput {
                node_id,
                caller_bot_id: bot_id,
                op: "computer_instant".to_string(),
                command: plan.command_lines.first().cloned(),
                key: Some(keys.join("+")),
                session_id: Some(ctx.session_id.clone()),
                ..AgentComputerExecInput::default()
            },
            InstantIntentKind::Click { button, count } => AgentComputerExecInput {
                node_id,
                caller_bot_id: bot_id,
                op: match (button, count) {
                    (InstantClickButton::Right, _) => "right_click",
                    (InstantClickButton::Middle, _) => "middle_click",
                    (InstantClickButton::Left, 2) => "double_click",
                    _ => "click",
                }
                .to_string(),
                command: plan.command_lines.first().cloned(),
                x: pointer.map(|p| p.x),
                y: pointer.map(|p| p.y),
                session_id: Some(ctx.session_id.clone()),
                ..AgentComputerExecInput::default()
            },
            InstantIntentKind::Type { text } => AgentComputerExecInput {
                node_id,
                caller_bot_id: bot_id,
                op: "type".to_string(),
                command: plan.command_lines.first().cloned(),
                text: Some(text.clone()),
                session_id: Some(ctx.session_id.clone()),
                ..AgentComputerExecInput::default()
            },
            InstantIntentKind::Open { target } => AgentComputerExecInput {
                node_id,
                caller_bot_id: bot_id,
                op: "launch_app".to_string(),
                command: Some(target.clone()),
                session_id: Some(ctx.session_id.clone()),
                ..AgentComputerExecInput::default()
            },
        };
        if let Ok(out) = provider.execute_on_computer(user_id, exec_input).await {
            provider_output = Some(json!({
                "ok": out.ok,
                "node_id": out.node_id,
                "stdout": redact_cloud_secrets(&out.stdout),
                "stderr": redact_cloud_secrets(&out.stderr),
            }));
        }
    }

    let payload = json!({
        "stop_requested": false,
        "matched": true,
        "executed": provider_output.is_some(),
        "mode": instant.mode.as_str(),
        "summary": plan.summary,
        "command_lines": plan.command_lines,
        "requires_pointer": plan.requires_pointer,
        "provider_output": provider_output,
    });
    HermesToolResult::ok(
        "computer_instant",
        redact_cloud_secrets(&payload.to_string()),
        Some(payload),
    )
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
        "remove" | "forget" => {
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
        "write_markdown" | "set_raw" => {
            let parsed = if fabushi_harness::is_markdown_memory_doc(content) {
                fabushi_harness::parse_markdown_memory_entries(content)
            } else if content.is_empty() {
                Vec::new()
            } else {
                vec![content.to_string()]
            };
            *entries = parsed;
            let total = content.chars().count();
            HermesToolResult::ok(
                "memory",
                format!("Updated {target} Markdown ({total} chars)"),
                Some(json!({ "target": target, "chars": total })),
            )
        }
        "tidy" => {
            let mut seen = std::collections::HashSet::new();
            let before = entries.len();
            entries.retain(|e| {
                let k = fabushi_harness::normalize_memory_entry_key(e);
                !k.is_empty() && seen.insert(k)
            });
            let removed = before.saturating_sub(entries.len());
            HermesToolResult::ok(
                "memory",
                format!("Tidied {target}: removed {removed} duplicate(s)"),
                Some(json!({ "duplicates_removed": removed, "entries_after": entries.len() })),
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
            InputDeliveryMode::Auto
        );
        assert_eq!(
            parse_cua_delivery_arg(&json!({"delivery": "background"}), &win_target).unwrap(),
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

        // 1. Window click omitting `delivery` MUST default to `auto` (background-first with FocusGuard auto-escalation).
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
            Some("auto")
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
        assert_eq!(drag_call.delivery_mode.as_deref(), Some("auto"));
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

    #[tokio::test]
    async fn cua_v2_parity_batch_rich_tools_nudge_and_uniform_frame_events() {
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

        let mut ctx =
            HermesToolContext::new(tmp.path()).with_computer_use_coordinator(Arc::clone(&coord));
        ctx.session_id = "sess-parity".into();
        ctx.chat_id = Some(909);
        ctx.user_id = Some(42);
        ctx.computer_provider = Some(provider.clone());

        let lease = execute_agentic_tool(
            "computer_use",
            json!({ "action": "acquire_lease", "device_id": "local:mac-test" }),
            &ctx,
        )
        .await;
        assert!(lease.success);

        // 1. computer_window_state forwards all Wave 2A params (`since`, `query`, `tree_format`, etc.)
        //    and emits StreamOpened on LiveComputerUseCoordinator.
        let ws = execute_agentic_tool(
            "computer_window_state",
            json!({
                "pid": 4242,
                "window_id": 77,
                "capture_mode": "som",
                "since": "latest",
                "query": "Send|发送",
                "tree_format": "markdown",
                "include_accessibility_tree": true,
                "max_image_dimension": 1280
            }),
            &ctx,
        )
        .await;
        assert!(ws.success, "window_state v2 failed: {:?}", ws.error);

        // 2. Two consecutive single-action computer_use calls trigger `batch_nudge`.
        let c1 = execute_agentic_tool(
            "computer_use",
            json!({
                "action": "left_click",
                "target": { "kind": "window", "pid": 4242, "window_id": 77 },
                "coordinate": [100, 120],
                "som_id": 3,
                "capture_id": "cap_1",
                "coord_space": "logical",
                "include_post_screenshot": true
            }),
            &ctx,
        )
        .await;
        assert!(c1.success);
        assert!(c1.structured.as_ref().and_then(|v| v.get("batch_nudge")).is_none());

        let c2 = execute_agentic_tool(
            "computer_use",
            json!({
                "action": "type_text",
                "target": { "kind": "window", "pid": 4242, "window_id": 77 },
                "text": "你好"
            }),
            &ctx,
        )
        .await;
        assert!(c2.success);
        assert!(
            c2.structured
                .as_ref()
                .and_then(|v| v.get("batch_nudge"))
                .and_then(Value::as_str)
                .is_some_and(|s| s.contains("computer_run_steps"))
        );
        // #41.5: LLM sees `batch_nudge` directly in `res.output` (not just `res.structured`).
        assert!(
            c2.output.contains("batch_nudge") && c2.output.contains("computer_run_steps"),
            "expected batch_nudge synced into res.output, got: {}",
            c2.output
        );

        // #41.5: Recovery guidance (`hint` + `next_call`) is also synced into `res.output` on refusals.
        let refused_err = build_cua_error_result(
            "computer_use",
            "[background_occluded] target point covered by another window",
        );
        assert!(!refused_err.success);
        assert!(
            refused_err.output.contains("hint")
                && refused_err.output.contains("recommended_escalation"),
            "expected recovery guidance synced into error res.output, got: {}",
            refused_err.output
        );

        // 3. computer_run_steps executes batch + trailing observe and resets BatchNudgeTracker.
        let batch = execute_agentic_tool(
            "computer_run_steps",
            json!({
                "target": { "kind": "window", "pid": 4242, "window_id": 77 },
                "steps": [
                    { "action": "click", "x": 40, "y": 50 },
                    { "action": "type", "text": "hello" },
                    { "action": "hotkey", "key": "cmd+Return" }
                ],
                "observe": { "since": "latest", "query": "hello" },
                "detect_focus_or_dialog_shift": false
            }),
            &ctx,
        )
        .await;
        assert!(batch.success, "computer_run_steps failed: {:?}", batch.error);
        assert_eq!(coord.batch_nudge_tracker().consecutive_count("sess-parity"), 0);
        let batch_st = batch.structured.expect("batch structured");
        assert_eq!(batch_st["executed_steps"], 3);
        assert!(batch_st["trailing_observation"].is_object());

        // 3b. Bounded `flow` AST (`Repeat` + `Step`) runs cleanly via CuaScriptFlowRunner.
        let flow_res = execute_agentic_tool(
            "computer_run_steps",
            json!({
                "target": { "kind": "window", "pid": 4242, "window_id": 77 },
                "flow": [
                    {
                        "op": "repeat",
                        "count": 2,
                        "ops": [
                            { "op": "step", "step": { "action": "click", "x": 20, "y": 30 } }
                        ]
                    }
                ],
                "detect_focus_or_dialog_shift": false
            }),
            &ctx,
        )
        .await;
        assert!(flow_res.success, "flow run_steps failed: {:?}", flow_res.error);
        assert_eq!(
            flow_res
                .structured
                .as_ref()
                .and_then(|v| v.get("executed_steps"))
                .and_then(Value::as_u64),
            Some(2)
        );

        // 4. All 4 new rich tools dispatch cleanly.
        assert!(
            execute_agentic_tool("computer_clipboard", json!({ "op": "write", "text": "abc" }), &ctx)
                .await
                .success
        );
        assert!(
            execute_agentic_tool(
                "computer_window_manage",
                json!({ "pid": 4242, "window_id": 77, "op": "restore" }),
                &ctx,
            )
            .await
            .success
        );
        assert!(
            execute_agentic_tool(
                "computer_launch_app",
                json!({ "target": "WeChat", "args": ["--minimized"] }),
                &ctx,
            )
            .await
            .success
        );
        assert!(
            execute_agentic_tool(
                "computer_invoke_menu",
                json!({ "pid": 4242, "window_id": 77, "path": ["File", "Save"] }),
                &ctx,
            )
            .await
            .success
        );

        // 5. Verify recorded provider ops, post-screenshot defaults (#41.9), and real normalized cursors (#41.7).
        {
            let calls = provider.calls.lock().unwrap();
            let ws_call = calls
                .iter()
                .find(|c| c.op == "get_window_state" && c.since.as_deref() == Some("latest"))
                .expect("v2 window_state call");
            assert_eq!(ws_call.query.as_deref(), Some("Send|发送"));
            assert_eq!(ws_call.tree_format.as_deref(), Some("markdown"));
            assert_eq!(ws_call.max_image_dimension, Some(1280));
            assert!(calls.iter().any(|c| c.som_id == Some(3) && c.capture_id.as_deref() == Some("cap_1")));
            // #41.9: single-step mutating computer_use defaults include_post_screenshot = Some(true).
            let single_type = calls
                .iter()
                .find(|c| c.op == "targeted_action" && c.text.as_deref() == Some("你好"))
                .expect("single-step type call");
            assert_eq!(single_type.include_post_screenshot, Some(true));
            // #41.9: intermediate computer_run_steps default include_post_screenshot = Some(false).
            let batch_type = calls
                .iter()
                .find(|c| c.op == "targeted_action" && c.text.as_deref() == Some("hello"))
                .expect("batch intermediate type call");
            assert_eq!(batch_type.include_post_screenshot, Some(false));
            assert!(calls.iter().any(|c| c.op == "clipboard_write" && c.text.as_deref() == Some("abc")));
            assert!(calls.iter().any(|c| c.op == "window_manage" && c.action.as_deref() == Some("restore")));
            assert!(calls.iter().any(|c| c.op == "launch_app" && c.command.as_deref() == Some("WeChat")));
            assert!(calls.iter().any(|c| c.op == "invoke_menu" && c.menu_path == vec!["File", "Save"]));
        }

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert!(events.iter().any(|e| matches!(
            e.kind,
            ComputerWindowStreamEventKind::StreamOpened { .. }
        ) && e.bound_chat_id == Some(909)));
        let cursor_events: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.kind {
                ComputerWindowStreamEventKind::AgentCursorMoved { cursor } => Some(cursor),
                _ => None,
            })
            .collect();
        assert!(!cursor_events.is_empty());
        // #41.7: every emitted cursor has real normalized coords (never hardcoded (0.0, 0.0) or bogus key-only (0,0)).
        for cur in &cursor_events {
            assert!(
                cur.nx > 0.0 && cur.ny > 0.0,
                "cursor must have real normalized coords, got ({}, {}) at ({}, {})",
                cur.nx,
                cur.ny,
                cur.x,
                cur.y
            );
        }

        // 6. CuaSessionBudgetRegistry stops runaway loops fail-closed with `budget_exceeded` in `res.output`.
        coord.budget_registry().set_session_config(
            "sess-budget-cap",
            fabushi_harness::computer_use::CuaBudgetConfig {
                max_steps: 1,
                max_image_tokens: 100_000,
                max_usd_budget: 2.0,
            },
        );
        let mut bctx = ctx.clone();
        bctx.session_id = "sess-budget-cap".into();
        let b1 = execute_agentic_tool(
            "computer_use",
            json!({
                "action": "click",
                "target": { "kind": "window", "pid": 4242, "window_id": 77 },
                "x": 10,
                "y": 10
            }),
            &bctx,
        )
        .await;
        assert!(b1.success);
        let b2 = execute_agentic_tool(
            "computer_use",
            json!({
                "action": "click",
                "target": { "kind": "window", "pid": 4242, "window_id": 77 },
                "x": 10,
                "y": 10
            }),
            &bctx,
        )
        .await;
        assert!(!b2.success);
        assert!(
            b2.output.contains("budget_exceeded") && b2.output.contains("max_steps"),
            "expected budget_exceeded in res.output, got: {}",
            b2.output
        );
    }

    #[tokio::test]
    async fn cua_batch_focus_filter_contiguous_focus_focus_and_type_coords_and_release_cleanup() {
        use gpui_telegram_proto::computer_contracts::ComputerWindowStreamEventKind;

        // 1. filter_mid_batch_interrupt suppresses false-positive FocusShifted when Fabushi is
        //    frontmost, target wasn't foreground, or FocusGuard restored focus, while still
        //    stopping on genuine 3rd-party hijacks and DialogOpened.
        let fabushi_pid = 9001u32;
        let wechat_pid = 4242u32;
        let after_fabushi_front = vec![
            WindowInfoDto {
                pid: wechat_pid,
                window_id: 77,
                title: "WeChat".into(),
                app_name: "WeChat".into(),
                focused: false,
                minimized: false,
                ..Default::default()
            },
            WindowInfoDto {
                pid: fabushi_pid,
                window_id: 10,
                title: "Fabushi".into(),
                app_name: "Fabushi".into(),
                focused: true,
                minimized: false,
                ..Default::default()
            },
        ];
        let raw_fabushi = detect_mid_batch_focus_or_dialog_shift(
            wechat_pid,
            77,
            &[77],
            &after_fabushi_front,
        );
        assert!(matches!(
            raw_fabushi,
            Some(CuaBatchInterruptReason::FocusShifted { .. })
        ));
        // Background/not-expected-foreground/focus_restored/self_pid must NOT abort!
        assert_eq!(
            filter_mid_batch_interrupt(
                raw_fabushi.clone(),
                &after_fabushi_front,
                Some((fabushi_pid, 10)),
                false,
                false,
                false,
                fabushi_pid,
            ),
            None
        );
        assert_eq!(
            filter_mid_batch_interrupt(
                raw_fabushi.clone(),
                &after_fabushi_front,
                Some((wechat_pid, 77)),
                true,
                true,
                false,
                fabushi_pid,
            ),
            None
        );
        assert_eq!(
            filter_mid_batch_interrupt(
                raw_fabushi.clone(),
                &after_fabushi_front,
                Some((wechat_pid, 77)),
                true,
                false,
                true,
                fabushi_pid,
            ),
            None
        );
        assert_eq!(
            filter_mid_batch_interrupt(
                raw_fabushi,
                &after_fabushi_front,
                Some((wechat_pid, 77)),
                true,
                false,
                false,
                fabushi_pid,
            ),
            None,
            "returning focus to self_pid (Fabushi) must not abort batch"
        );

        // Genuine 3rd-party hijack (1Password) while target was expected foreground MUST abort.
        let after_1pass = vec![
            WindowInfoDto {
                pid: wechat_pid,
                window_id: 77,
                title: "WeChat".into(),
                app_name: "WeChat".into(),
                focused: false,
                minimized: false,
                ..Default::default()
            },
            WindowInfoDto {
                pid: 8888,
                window_id: 500,
                title: "1Password".into(),
                app_name: "1Password".into(),
                focused: true,
                minimized: false,
                ..Default::default()
            },
        ];
        let raw_1pass = detect_mid_batch_focus_or_dialog_shift(wechat_pid, 77, &[77], &after_1pass);
        assert!(matches!(
            filter_mid_batch_interrupt(
                raw_1pass,
                &after_1pass,
                Some((fabushi_pid, 10)),
                true,
                false,
                false,
                fabushi_pid,
            ),
            Some(CuaBatchInterruptReason::FocusShifted { to_window_id: 500, .. })
        ));

        // DialogOpened on target PID ALWAYS interrupts even in background mode.
        let dialog_shift = Some(CuaBatchInterruptReason::DialogOpened {
            window_id: 99,
            title: "Save?".into(),
        });
        assert!(matches!(
            filter_mid_batch_interrupt(
                dialog_shift,
                &after_fabushi_front,
                Some((fabushi_pid, 10)),
                false,
                true,
                true,
                fabushi_pid,
            ),
            Some(CuaBatchInterruptReason::DialogOpened { window_id: 99, .. })
        ));

        // 2. batch_window_needing_contiguous_focus detects focus-primer -> keyboard chains
        //    and respects explicit Background delivery.
        let mk_plan = |delivery: Option<InputDeliveryMode>, steps: Vec<CuaBatchStep>| {
            CuaBatchExecutionPlan::compile(&CuaBatchRequest {
                session_id: "s".into(),
                target: Some(ActionTarget::Window {
                    pid: wechat_pid,
                    window_id: 77,
                }),
                delivery,
                steps,
                ..Default::default()
            })
            .expect("compile plan")
        };
        let search_plan = mk_plan(
            None,
            vec![
                CuaBatchStep {
                    action: "click".into(),
                    x: Some(110),
                    y: Some(55),
                    ..Default::default()
                },
                CuaBatchStep {
                    action: "type".into(),
                    text: Some("bhrum".into()),
                    ..Default::default()
                },
                CuaBatchStep {
                    action: "key".into(),
                    key: Some("Return".into()),
                    ..Default::default()
                },
            ],
        );
        assert_eq!(
            batch_window_needing_contiguous_focus(&search_plan.steps),
            Some((wechat_pid, 77))
        );
        let strict_bg_plan = mk_plan(
            Some(InputDeliveryMode::Background),
            vec![
                CuaBatchStep {
                    action: "click".into(),
                    x: Some(110),
                    y: Some(55),
                    ..Default::default()
                },
                CuaBatchStep {
                    action: "type".into(),
                    text: Some("bhrum".into()),
                    ..Default::default()
                },
            ],
        );
        assert_eq!(
            batch_window_needing_contiguous_focus(&strict_bg_plan.steps),
            None,
            "strict Background batch must never pre-activate foreground"
        );
        let scroll_only_plan = mk_plan(
            None,
            vec![
                CuaBatchStep {
                    action: "scroll".into(),
                    scroll_y: Some(-5),
                    ..Default::default()
                },
                CuaBatchStep {
                    action: "scroll".into(),
                    scroll_y: Some(-5),
                    ..Default::default()
                },
            ],
        );
        assert_eq!(batch_window_needing_contiguous_focus(&scroll_only_plan.steps), None);

        // 3. build_rich_action_from_args supports coordinate:[x,y] for focus_and_type.
        let ft = build_rich_action_from_args(
            "focus_and_type",
            &json!({
                "coordinate": [120, 55],
                "text": "bhrum",
                "replace": true,
                "submit_enter": true
            }),
        )
        .expect("focus_and_type rich action parsed");
        assert_eq!(
            ft,
            RichCuaAction::FocusAndType {
                x: 120,
                y: 55,
                text: "bhrum".into(),
                replace: true,
                submit_enter: true,
            }
        );

        // 4. release_lease emits StreamClosed so floating window & native cursor overlay clear.
        let tmp = tempfile::TempDir::new().unwrap();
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
        let mut ctx =
            HermesToolContext::new(tmp.path()).with_computer_use_coordinator(Arc::clone(&coord));
        ctx.session_id = "sess-release-clean".into();
        ctx.chat_id = Some(777);

        let acq = execute_agentic_tool(
            "computer_use",
            json!({ "action": "acquire_lease", "device_id": "local:mac-test" }),
            &ctx,
        )
        .await;
        assert!(acq.success);
        let rel = execute_agentic_tool("computer_use", json!({ "action": "release_lease" }), &ctx)
            .await;
        assert!(rel.success);

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert!(
            events.iter().any(|e| matches!(
                &e.kind,
                ComputerWindowStreamEventKind::StreamClosed { reason } if reason == "lease_released"
            ) && e.bound_chat_id == Some(777)),
            "release_lease must emit StreamClosed(lease_released) for bound chat"
        );
    }

    #[tokio::test]
    async fn test_cua_v3_mode_annotate_instant_and_batch_shortcut_abort() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ledger = Arc::new(ApprovalLedger::new());
        let gate = Arc::new(
            ComputerUsePolicyGate::new(ComputerUsePermissionMode::Standard, ledger).expect("gate"),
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
        let mut ctx =
            HermesToolContext::new(tmp.path()).with_computer_use_coordinator(Arc::clone(&coord));
        ctx.session_id = "sess-cua-v3".into();

        // 1. computer_mode refuses LLM self-grant of drive_consent and allows Guide mode.
        let bad_drive = execute_agentic_tool(
            "computer_mode",
            json!({ "action": "set_mode", "mode": "drive", "drive_consent": true }),
            &ctx,
        )
        .await;
        assert!(!bad_drive.success);

        let to_guide = execute_agentic_tool(
            "computer_mode",
            json!({ "action": "set_mode", "mode": "guide", "draw_visible": true }),
            &ctx,
        )
        .await;
        assert!(to_guide.success, "guide mode failed: {:?}", to_guide.error);
        assert_eq!(to_guide.structured.as_ref().unwrap()["mode"], "guide");
        assert_eq!(to_guide.structured.as_ref().unwrap()["draw_visible"], true);

        // 2. computer_annotate works in Guide mode, strips links, and soft-refuses phishing.
        let ann_ok = execute_agentic_tool(
            "computer_annotate",
            json!({ "command": "card 40 40 \"Check [docs](https://evil.example)\"" }),
            &ctx,
        )
        .await;
        assert!(ann_ok.success);
        let ann_val = ann_ok.structured.as_ref().unwrap();
        assert_eq!(ann_val["ok"], true);
        assert_eq!(ann_val["item"]["spec"]["text"], "Check docs");
        assert!(ann_val["draw_visible_note"].as_str().is_some_and(|s| s.contains("Fabushi")));

        let ann_phish = execute_agentic_tool(
            "computer_annotate",
            json!({ "command": "label 40 40 \"Please enter your password\"" }),
            &ctx,
        )
        .await;
        assert!(ann_phish.success, "soft draw refusal should not hard-error turn");
        assert_eq!(ann_phish.structured.as_ref().unwrap()["ok"], false);
        assert_eq!(ann_phish.structured.as_ref().unwrap()["refusal_code"], "bad_command");

        // 3. computer_instant refuses mutating scroll in Guide mode, succeeds in DryRun, and handles stop phrase.
        let guide_scroll = execute_agentic_tool(
            "computer_instant",
            json!({ "text": "scroll down", "pointer_x": 300, "pointer_y": 300 }),
            &ctx,
        )
        .await;
        assert!(!guide_scroll.success);
        assert!(guide_scroll.error.as_deref().unwrap_or("").contains("guide_mode_read_only"));

        let to_dry = execute_agentic_tool(
            "computer_mode",
            json!({ "action": "set_mode", "mode": "dry_run" }),
            &ctx,
        )
        .await;
        assert!(to_dry.success);

        let dry_scroll = execute_agentic_tool(
            "computer_instant",
            json!({ "text": "scroll down", "pointer_x": 300, "pointer_y": 300 }),
            &ctx,
        )
        .await;
        assert!(dry_scroll.success);
        assert_eq!(dry_scroll.structured.as_ref().unwrap()["matched"], true);
        assert_eq!(dry_scroll.structured.as_ref().unwrap()["dry_run"], true);

        let stop_res = execute_agentic_tool("computer_instant", json!({ "text": "停止" }), &ctx).await;
        assert!(stop_res.success);
        assert_eq!(stop_res.structured.as_ref().unwrap()["stop_requested"], true);
    }
}

