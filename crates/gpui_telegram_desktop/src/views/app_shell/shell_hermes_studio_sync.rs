//! Hermes Studio, ACP Tasks, MCP tools, Cron, Memory, and Provider state synchronization.

use gpui::{AppContext, AsyncApp, Context, WeakEntity};
use gpui_telegram_client::net::hermes_client::{
    HermesApprovalDecisionRequest, HermesCommandRequest, HermesCreateKanbanBoardRequest,
    HermesCreateKanbanCardRequest, HermesHonchoRequest, HermesMemoryMutationRequest,
    HermesMoveKanbanCardRequest, HermesRollbackRequest, HermesSaveProviderRequest,
    HermesSaveSkillRequest, HermesSessionBranchRequest, HermesSessionSearchRequest,
    HermesUpdateToolsetsRequest,
};
use serde_json::json;

use crate::components::tool_permission_dock::ToolApprovalDecision;
use crate::i18n::tr_str;
use crate::views::app_shell::shell_actions::{
    resolve_active_target_chat_id, shell_mcp_to_entries, shell_tasks_to_acp_entries,
};
use crate::views::app_shell::shell_panels::{parse_acp_tasks, parse_mcp_servers, parse_mcp_tools};
use crate::views::app_shell::shell_truth::ClientCallFence;
use crate::views::global_tasks_workspace::{
    CronHistoryEntry, ScheduledWorkflowItem, TasksWorkspaceAction,
};
use crate::views::shell::AppShell;

fn preset_toolsets_for_name(preset: &str) -> Vec<String> {
    let items: &[&str] = match preset {
        "safe" => &[
            "core",
            "web",
            "file",
            "memory",
            "vision",
            "audio_tts",
            "audio_stt",
            "kanban",
            "todo",
        ],
        "full" => &[
            "core",
            "web",
            "terminal",
            "file",
            "memory",
            "skills",
            "vision",
            "image_gen",
            "video_gen",
            "browser",
            "audio_tts",
            "audio_stt",
            "cronjob",
            "subagents",
            "mcp",
            "kanban",
            "todo",
            "clarify",
            "approval",
            "session_search",
            "delegate",
            "honcho",
            "rl",
            "code_exec",
            "computer_use",
            "talk_mode",
            "telegram_bridge",
            "voice_call",
        ],
        _ => &[
            "core",
            "web",
            "terminal",
            "file",
            "memory",
            "skills",
            "vision",
            "audio_tts",
            "audio_stt",
            "cronjob",
            "subagents",
            "mcp",
            "kanban",
            "todo",
            "clarify",
            "approval",
            "session_search",
            "delegate",
            "honcho",
            "code_exec",
            "computer_use",
            "talk_mode",
            "telegram_bridge",
            "voice_call",
        ],
    };
    items.iter().map(|s| (*s).to_string()).collect()
}

fn spawn_honcho_request(
    fence: ClientCallFence,
    bot_id: Option<u64>,
    req: HermesHonchoRequest,
    cx: &mut Context<AppShell>,
) {
    cx.spawn(
        async move |weak: WeakEntity<AppShell>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .hermes
                .post_honcho_for_bot(&fence.token, bot_id, &req)
                .await;
            let _ = weak.update(app, |s, cx| {
                if !fence.is_valid(s) {
                    return;
                }
                if let Ok(h) = res {
                    s.tasks_workspace.update(cx, |w, w_cx| {
                        w.sync_honcho_state(h);
                        w_cx.notify();
                    });
                }
                cx.notify();
            });
        },
    )
    .detach();
}

macro_rules! spawn_and_refresh {
    ($cx:expr, $fence:expr, |$f:ident| $fut:expr) => {{
        let $f = $fence.clone();
        $cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !$f.preflight_ui(&weak, app).await {
                return;
            }
            let _ = $fut.await;
            let _ = weak.update(app, |s, cx| {
                if !$f.is_valid(s) {
                    return;
                }
                s.refresh_tasks_and_mcp(cx);
            });
        })
        .detach()
    }};
}

fn summarize_workflow_run_state(run: &fabushi_harness::WorkflowRunState) -> String {
    let mode_tag = if run.dry_run { "Dry-Run" } else { "Live" };
    let mut parts = vec![format!("{mode_tag} · {} Token", run.llm_tokens_used)];
    if let Some(ref cp) = run.pending_takeover {
        parts.push(format!("Takeover: {}", cp.reason));
    } else if let Some(ref reason) = run.pending_approval_reason {
        parts.push(format!("Approval: {reason}"));
    } else if let Some(ref err) = run.last_error {
        parts.push(format!("Error: {err}"));
    } else if let Some(last_trace) = run
        .traces
        .iter()
        .rev()
        .find(|t| t.node_kind != "trigger")
    {
        if let Some(ref stdout) = last_trace.stdout_preview {
            let trimmed = stdout.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.chars().take(180).collect());
            }
        } else if let Some(ref out) = last_trace.output {
            let s = match out {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            parts.push(s.chars().take(180).collect());
        }
    }
    parts.join(" · ")
}

fn summarize_workflow_run_report(report: &fabushi_harness::WorkflowRunReport) -> String {
    let mode_tag = if report.dry_run { "Dry-Run" } else { "Live" };
    let mut parts = vec![format!(
        "{} · {} · {} Token · {}ms",
        report.runtime, mode_tag, report.llm_tokens_used, report.duration_ms
    )];
    if let Some(ref cp) = report.pending_takeover {
        parts.push(format!("Takeover: {}", cp.reason));
    } else if let Some(ref reason) = report.pending_approval_reason {
        parts.push(format!("Approval: {reason}"));
    } else if let Some(ref err) = report.error {
        parts.push(format!("Error: {err}"));
    } else if let Some(last_trace) = report
        .traces
        .iter()
        .rev()
        .find(|t| t.node_kind != "trigger")
    {
        if let Some(ref stdout) = last_trace.stdout_preview {
            let trimmed = stdout.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.chars().take(200).collect());
            }
        }
    }
    parts.join(" · ")
}

impl AppShell {
    /// Refreshes available Hermes slash commands for composer autocomplete.
    pub fn refresh_hermes_commands(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            if let Ok(cmds) = fence.client.hermes.list_commands(&fence.token, None).await {
                let _ = weak.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    shell.composer.update(cx, |c, c_cx| {
                        c.set_hermes_commands(cmds);
                        c_cx.notify();
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Synchronizes all local `FabushiWorkflowService` workflows and persisted SQLite runs into
    /// `GlobalTasksWorkspace` so Desktop users see and control internal scheduled workflows even
    /// without a remote server connection.
    pub fn sync_local_workflows_to_tasks_workspace(&mut self, cx: &mut Context<Self>) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let svc = self.ensure_fabushi_harness().workflow_service();
        let records = svc.list_workflows(None, None, false).unwrap_or_default();
        let runs = svc.list_runs(None, 30).unwrap_or_default();

        let mut wf_names: std::collections::HashMap<String, String> =
            std::collections::HashMap::with_capacity(records.len());
        let mut items: Vec<ScheduledWorkflowItem> = Vec::with_capacity(records.len());

        for rec in &records {
            wf_names.insert(rec.workflow_id.clone(), rec.name.clone());
            let has_browser_op = rec.workflow.nodes.iter().any(|n| {
                matches!(
                    &n.kind,
                    fabushi_harness::FlowNodeKind::Run { ops, .. }
                        if ops.iter().any(|op| matches!(op, fabushi_harness::RunOp::BrowserScript { .. }))
                )
            });
            let mode_label = match (rec.mode, has_browser_op) {
                (_, true) => if is_zh {
                    "浏览器工作流 · 0 Token"
                } else {
                    "Browser Workflow · 0 Token"
                },
                (fabushi_harness::WorkflowExecutionMode::ZeroTokenScript, false) => if is_zh {
                    "纯脚本 · 0 Token"
                } else {
                    "Pure Script · 0 Token"
                },
                (fabushi_harness::WorkflowExecutionMode::ZeroTokenWorkflow, false) => if is_zh {
                    "纯工作流 · 0 Token"
                } else {
                    "Pure Workflow · 0 Token"
                },
                (fabushi_harness::WorkflowExecutionMode::HybridWorkflow, false) => if is_zh {
                    "混合工作流"
                } else {
                    "Hybrid Workflow"
                },
                (fabushi_harness::WorkflowExecutionMode::AiPrompt, false) => if is_zh {
                    "AI 定时"
                } else {
                    "AI Scheduled"
                },
            }
            .to_string();

            let schedule_label = match &rec.schedule {
                Some(fabushi_harness::ScheduleSpec::Cron {
                    expression,
                    timezone,
                }) => match timezone.as_deref().filter(|s| !s.trim().is_empty()) {
                    Some(tz) => format!("{expression} ({tz})"),
                    None => expression.clone(),
                },
                Some(fabushi_harness::ScheduleSpec::Interval { every_ms, .. }) => {
                    let secs = (*every_ms / 1000).max(1);
                    if is_zh {
                        format!("每 {secs} 秒")
                    } else {
                        format!("Every {secs}s")
                    }
                }
                Some(fabushi_harness::ScheduleSpec::OnceAt { run_at_ms }) => {
                    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(*run_at_ms)
                        .map(|dt| dt.to_rfc3339())
                        .unwrap_or_else(|| format!("at {run_at_ms}ms"))
                }
                None => if is_zh { "仅手动触发" } else { "Manual only" }.to_string(),
            };

            let next_run_label = if rec.enabled {
                rec.schedule.as_ref().and_then(|spec| {
                    svc.preview_schedule(spec, 1)
                        .ok()
                        .and_then(|list| list.into_iter().next())
                        .map(|p| p.rfc3339)
                })
            } else {
                None
            };

            let latest_run = runs.iter().find(|r| r.workflow_id == rec.workflow_id);
            let (pending_cp_run_id, pending_cp_reason) = match latest_run {
                Some(r)
                    if matches!(
                        r.status,
                        fabushi_harness::WorkflowRunStatus::PausedForTakeover
                            | fabushi_harness::WorkflowRunStatus::PausedForApproval
                    ) =>
                {
                    let reason = r
                        .pending_takeover
                        .as_ref()
                        .map(|t| t.reason.clone())
                        .or_else(|| r.pending_approval_reason.clone())
                        .unwrap_or_else(|| "Human checkpoint required".to_string());
                    (Some(r.run_id.clone()), Some(reason))
                }
                _ => (None, None),
            };

            let status_label = if pending_cp_run_id.is_some() {
                if is_zh { "待人工接管" } else { "Needs Takeover" }
            } else if !rec.enabled {
                if is_zh { "已暂停" } else { "Paused" }
            } else if rec.last_run_status == Some(fabushi_harness::WorkflowRunStatus::Failed) {
                if is_zh { "上次失败" } else { "Last Failed" }
            } else {
                if is_zh { "运行中" } else { "Active" }
            }
            .to_string();

            let last_run_summary = latest_run.map(summarize_workflow_run_state);

            items.push(ScheduledWorkflowItem {
                id: rec.workflow_id.clone(),
                name: rec.name.clone(),
                mode_label,
                schedule_label,
                next_run_label,
                status_label,
                enabled: rec.enabled,
                is_local_workflow: true,
                last_run_summary,
                pending_checkpoint_run_id: pending_cp_run_id,
                pending_checkpoint_reason: pending_cp_reason,
            });
        }

        let history: Vec<CronHistoryEntry> = runs
            .iter()
            .map(|r| CronHistoryEntry {
                job_id: r.workflow_id.clone(),
                job_name: wf_names
                    .get(&r.workflow_id)
                    .cloned()
                    .unwrap_or_else(|| r.workflow_id.clone()),
                status: r.status.as_str().to_string(),
                summary: summarize_workflow_run_state(r),
                ran_at_ms: r.finished_at_ms.unwrap_or(r.updated_at_ms),
            })
            .collect();

        self.tasks_workspace.update(cx, |w, w_cx| {
            w.sync_scheduled_workflows(items);
            if !history.is_empty() {
                w.sync_cron_history(history);
            }
            w_cx.notify();
        });
    }

    /// Fetches ACP tasks, MCP servers/tools, local workflows, and full Hermes Studio state.
    pub fn refresh_tasks_and_mcp(&mut self, cx: &mut Context<Self>) {
        self.sync_local_workflows_to_tasks_workspace(cx);
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        self.panel_state.tasks_loading = true;
        self.panel_state.mcp_loading = true;
        self.tasks_workspace
            .update(cx, |w, _| w.set_loading(true, None));
        let active_bot_id = self.active_chat_bot_id(cx);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let tasks_res = fence
                .client
                .list_tasks_with_token(&fence.token, fence.client_epoch)
                .await;
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let servers_res = fence
                .client
                .list_mcp_servers_with_token(&fence.token, fence.client_epoch)
                .await;
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let tools_res = fence
                .client
                .list_mcp_tools_with_token(&fence.token, fence.client_epoch)
                .await;
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let status_res = fence
                .client
                .hermes
                .status_for_bot(&fence.token, active_bot_id)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let kanban_res = fence
                .client
                .hermes
                .kanban_boards_for_bot(&fence.token, active_bot_id)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let approvals_res = fence
                .client
                .hermes
                .list_approvals_for_bot(&fence.token, active_bot_id)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let skills_res = fence
                .client
                .hermes
                .list_skills_for_bot(&fence.token, active_bot_id)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let memory_res = fence
                .client
                .hermes
                .get_memory_for_bot(&fence.token, active_bot_id)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let soul_res = fence
                .client
                .hermes
                .get_soul(&fence.token, active_bot_id)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let honcho_res = fence
                .client
                .hermes
                .get_honcho_for_bot(&fence.token, active_bot_id)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let toolsets_res = fence
                .client
                .hermes
                .list_toolsets_for_bot(&fence.token, active_bot_id)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let procs_res = fence
                .client
                .hermes
                .terminal_processes_for_bot(&fence.token, active_bot_id)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let cron_res = fence
                .client
                .hermes
                .list_cron_for_bot(&fence.token, active_bot_id)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let hb_res = fence
                .client
                .hermes
                .get_heartbeat_for_bot(&fence.token, active_bot_id)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let sessions_res = fence
                .client
                .hermes
                .list_sessions_for_bot(&fence.token, active_bot_id)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let providers_res = fence.client.hermes.list_providers(&fence.token).await.ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let usage_res = fence
                .client
                .hermes
                .usage_stats_for_bot(&fence.token, active_bot_id)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let cmds_res = fence
                .client
                .hermes
                .list_commands(&fence.token, None)
                .await
                .ok();
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let magpie_res = fence.client.hermes.magpie_state(&fence.token).await.ok();
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                shell.panel_state.tasks_loading = false;
                shell.panel_state.mcp_loading = false;
                if let Ok(v) = tasks_res {
                    shell.panel_state.tasks = parse_acp_tasks(&v);
                    shell.panel_state.tasks_loaded = true;
                }
                if let Ok(sv) = servers_res {
                    shell.panel_state.mcp_servers = parse_mcp_servers(&sv);
                }
                if let Ok(tv) = tools_res {
                    shell.panel_state.mcp_tools = parse_mcp_tools(&tv);
                }
                shell.panel_state.mcp_loaded = true;
                let acp = shell_tasks_to_acp_entries(&shell.panel_state.tasks);
                let mcp = shell_mcp_to_entries(
                    &shell.panel_state.mcp_servers,
                    &shell.panel_state.mcp_tools,
                );
                shell.tasks_workspace.update(cx, |w, w_cx| {
                    w.sync_tasks(acp);
                    w.sync_mcp_servers(mcp);
                    if let Some(st) = status_res {
                        w.sync_studio_status(st);
                    }
                    if let Some(kb) = kanban_res {
                        w.sync_kanban_boards(kb);
                    }
                    if let Some(ap) = approvals_res {
                        w.sync_hermes_approvals(ap);
                    }
                    if let Some(sk) = skills_res {
                        w.sync_skills(sk);
                    }
                    if let Some(mem) = memory_res {
                        w.sync_memory_state(mem);
                    }
                    if let Some(soul) = soul_res {
                        w.sync_soul_state(soul);
                    }
                    if let Some(honcho) = honcho_res {
                        w.sync_honcho_state(honcho);
                    }
                    if let Some(ts) = toolsets_res {
                        w.sync_toolsets(ts);
                    }
                    if let Some(procs) = procs_res {
                        w.sync_terminal_processes(procs);
                    }
                    if let Some(cron) = cron_res {
                        w.sync_cron_jobs(cron);
                    }
                    if let Some(hb) = hb_res {
                        w.sync_heartbeat(hb);
                    }
                    if let Some(sess) = sessions_res {
                        w.sync_sessions(sess);
                    }
                    if let Some(prov) = providers_res {
                        w.sync_providers(prov);
                    }
                    if let Some(usage) = usage_res {
                        w.sync_usage_summary(usage);
                    }
                    w.set_loading(false, None);
                    w_cx.notify();
                });
                if let Some(cmds) = cmds_res {
                    shell.composer.update(cx, |c, c_cx| {
                        c.set_hermes_commands(cmds);
                        c_cx.notify();
                    });
                }
                if let Some(ms) = magpie_res {
                    shell.apply_magpie_state_to_views(ms, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Dispatches actions emitted by the Global Tasks / Hermes Studio workspace panel.
    pub fn handle_tasks_workspace_action(
        &mut self,
        action: TasksWorkspaceAction,
        cx: &mut Context<Self>,
    ) {
        if matches!(action, TasksWorkspaceAction::OpenAiProvidersSettings) {
            self.open_ai_providers_settings(cx);
            return;
        }
        match action {
            TasksWorkspaceAction::DryRunWorkflowOrCron {
                id,
                is_local_workflow: true,
            } => {
                self.spawn_local_workflow_run(id, true, cx);
                return;
            }
            TasksWorkspaceAction::RunWorkflowOrCron {
                id,
                is_local_workflow: true,
            } => {
                self.spawn_local_workflow_run(id, false, cx);
                return;
            }
            TasksWorkspaceAction::ToggleWorkflowOrCron {
                id,
                enabled,
                is_local_workflow: true,
            } => {
                let svc = self.ensure_fabushi_harness().workflow_service();
                let res = if enabled {
                    svc.resume_workflow(&id)
                } else {
                    svc.pause_workflow(&id)
                };
                match res {
                    Ok(rec) => {
                        let msg = if self.active_lang_id().starts_with("zh") {
                            if enabled {
                                format!("已恢复工作流：{}", rec.name)
                            } else {
                                format!("已暂停工作流：{}", rec.name)
                            }
                        } else if enabled {
                            format!("Resumed workflow: {}", rec.name)
                        } else {
                            format!("Paused workflow: {}", rec.name)
                        };
                        self.show_non_chat_toast(msg, 2200, cx);
                    }
                    Err(e) => {
                        self.show_non_chat_toast(format!("Workflow toggle failed: {e}"), 3000, cx);
                    }
                }
                self.sync_local_workflows_to_tasks_workspace(cx);
                return;
            }
            TasksWorkspaceAction::DeleteWorkflowOrCron {
                id,
                is_local_workflow: true,
            } => {
                let svc = self.ensure_fabushi_harness().workflow_service();
                match svc.delete_workflow(&id) {
                    Ok(_) => {
                        let msg = if self.active_lang_id().starts_with("zh") {
                            format!("已删除工作流：{id}")
                        } else {
                            format!("Deleted workflow: {id}")
                        };
                        self.show_non_chat_toast(msg, 2200, cx);
                    }
                    Err(e) => {
                        self.show_non_chat_toast(format!("Workflow delete failed: {e}"), 3000, cx);
                    }
                }
                self.sync_local_workflows_to_tasks_workspace(cx);
                return;
            }
            TasksWorkspaceAction::ResumeWorkflowCheckpoint {
                run_id,
                workflow_id,
            } => {
                self.spawn_local_workflow_checkpoint_resume(run_id, workflow_id, cx);
                return;
            }
            TasksWorkspaceAction::RefreshAll if self.capture_client_fence().is_none() => {
                self.sync_local_workflows_to_tasks_workspace(cx);
                return;
            }
            other => {
                let Some(fence) = self.capture_client_fence() else {
                    return;
                };
                self.dispatch_remote_tasks_workspace_action(other, fence, cx);
            }
        }
    }

    fn spawn_local_workflow_run(
        &mut self,
        workflow_id: String,
        dry_run: bool,
        cx: &mut Context<Self>,
    ) {
        let svc = self.ensure_fabushi_harness().workflow_service();
        let rt_handle = self.client.runtime().handle().clone();
        let wf_name = svc
            .get_workflow(&workflow_id)
            .ok()
            .flatten()
            .map(|r| r.name)
            .unwrap_or_else(|| workflow_id.clone());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let wf_id_bg = workflow_id.clone();
            let res = rt_handle
                .spawn(async move {
                    svc.run_workflow_now(&wf_id_bg, dry_run, serde_json::Value::Null)
                        .await
                })
                .await;
            let _ = weak.update(app, |s, cx| {
                let (status, summary) = match res {
                    Ok(Ok(report)) => (
                        report.status.as_str().to_string(),
                        summarize_workflow_run_report(&report),
                    ),
                    Ok(Err(e)) => ("error".to_string(), e.to_string()),
                    Err(e) => ("error".to_string(), format!("Task join error: {e}")),
                };
                s.tasks_workspace.update(cx, |w, w_cx| {
                    w.record_cron_history(CronHistoryEntry {
                        job_id: workflow_id.clone(),
                        job_name: wf_name.clone(),
                        status,
                        summary: summary.clone(),
                        ran_at_ms: chrono::Utc::now().timestamp_millis(),
                    });
                    w_cx.notify();
                });
                s.sync_local_workflows_to_tasks_workspace(cx);
                s.show_non_chat_toast(format!("{wf_name}: {summary}"), 3200, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn spawn_local_workflow_checkpoint_resume(
        &mut self,
        run_id: String,
        workflow_id: String,
        cx: &mut Context<Self>,
    ) {
        let svc = self.ensure_fabushi_harness().workflow_service();
        let rt_handle = self.client.runtime().handle().clone();
        let decision = match svc.get_run(&run_id).ok().flatten().map(|r| r.status) {
            Some(fabushi_harness::WorkflowRunStatus::PausedForApproval) => {
                fabushi_harness::ResumeDecision::Approve {
                    payload: serde_json::Value::Null,
                }
            }
            _ => fabushi_harness::ResumeDecision::TakeoverCompleted {
                payload: serde_json::Value::Null,
                resume_step_index: None,
            },
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let rid = run_id.clone();
            let res = rt_handle
                .spawn(async move { svc.resume_checkpoint(&rid, decision).await })
                .await;
            let _ = weak.update(app, |s, cx| {
                let (status, summary) = match res {
                    Ok(Ok(report)) => (
                        report.status.as_str().to_string(),
                        summarize_workflow_run_report(&report),
                    ),
                    Ok(Err(e)) => ("error".to_string(), e.to_string()),
                    Err(e) => ("error".to_string(), format!("Task join error: {e}")),
                };
                s.tasks_workspace.update(cx, |w, w_cx| {
                    w.record_cron_history(CronHistoryEntry {
                        job_id: workflow_id.clone(),
                        job_name: workflow_id.clone(),
                        status,
                        summary: summary.clone(),
                        ran_at_ms: chrono::Utc::now().timestamp_millis(),
                    });
                    w_cx.notify();
                });
                s.sync_local_workflows_to_tasks_workspace(cx);
                s.show_non_chat_toast(format!("Resume {run_id}: {summary}"), 3200, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn dispatch_remote_tasks_workspace_action(
        &mut self,
        action: TasksWorkspaceAction,
        fence: ClientCallFence,
        cx: &mut Context<Self>,
    ) {
        let active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        let active_bot_id = self.active_chat_bot_id(cx);
        let active_session = self.rtc_talk.active_talk_session_id.clone();
        match action {
            TasksWorkspaceAction::RefreshAll => self.refresh_tasks_and_mcp(cx),
            TasksWorkspaceAction::CreateTask(goal) => {
                spawn_and_refresh!(cx, fence, |f| f.client.create_task_with_token(
                    &f.token,
                    f.client_epoch,
                    &json!({ "title": goal, "goal": goal })
                ));
            }
            TasksWorkspaceAction::ApproveTask(task_id) => {
                spawn_and_refresh!(cx, fence, |f| f.client.approve_task_with_token(
                    &f.token,
                    f.client_epoch,
                    &task_id,
                    true
                ));
            }
            TasksWorkspaceAction::CallMcpTool(server_id, tool_name) => {
                spawn_and_refresh!(cx, fence, |f| f.client.call_mcp_tool_with_token(
                    &f.token,
                    f.client_epoch,
                    &json!({ "server_id": server_id, "tool_name": tool_name })
                ));
            }
            TasksWorkspaceAction::ApprovePermission(req_id, decision) => {
                let allow = !matches!(decision, ToolApprovalDecision::Deny);
                spawn_and_refresh!(cx, fence, |f| f.client.approve_mcp_permission_with_token(
                    &f.token,
                    f.client_epoch,
                    &json!({ "request_id": req_id, "approved": allow })
                ));
            }
            TasksWorkspaceAction::CreateKanbanBoard(name) => {
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.kanban_create_board_for_bot(
                    &f.token,
                    active_bot_id,
                    &HermesCreateKanbanBoardRequest {
                        name,
                        columns: Some(vec![
                            "Backlog".into(),
                            "In Progress".into(),
                            "Review".into(),
                            "Done".into(),
                        ]),
                    }
                ));
            }
            TasksWorkspaceAction::CreateKanbanCard {
                board_id,
                title,
                column,
                priority,
            } => {
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.kanban_create_card_for_bot(
                    &f.token,
                    active_bot_id,
                    &HermesCreateKanbanCardRequest {
                        board_id,
                        title,
                        description: None,
                        column: Some(column),
                        priority: Some(priority),
                        assigned_agent: None,
                    }
                ));
            }
            TasksWorkspaceAction::MoveKanbanCard { card_id, column } => {
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.kanban_move_card_for_bot(
                    &f.token,
                    active_bot_id,
                    &card_id,
                    &HermesMoveKanbanCardRequest {
                        column: Some(column),
                        ..Default::default()
                    },
                ));
            }
            TasksWorkspaceAction::DeleteKanbanCard(card_id) => {
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.kanban_delete_card_for_bot(
                    &f.token,
                    active_bot_id,
                    &card_id
                ));
            }
            TasksWorkspaceAction::DecideHermesApproval {
                approval_id,
                decision,
            } => {
                let local_dec = match decision.trim().to_ascii_lowercase().as_str() {
                    "deny" | "denied" | "reject" => ToolApprovalDecision::Deny,
                    "approve_permanent" | "always" | "permanent" => {
                        ToolApprovalDecision::AllowAlways
                    }
                    _ => ToolApprovalDecision::AllowOnce,
                };
                if self.decide_local_tool_approval(&approval_id, local_dec, None, cx) {
                    return;
                }
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.decide_approval(
                    &f.token,
                    &approval_id,
                    &HermesApprovalDecisionRequest {
                        decision,
                        reason: None
                    },
                ));
            }
            TasksWorkspaceAction::SaveSkill {
                name,
                content,
                enabled,
            } => {
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.save_skill_for_bot(
                    &f.token,
                    active_bot_id,
                    &HermesSaveSkillRequest {
                        name,
                        description: None,
                        category: Some("workspace".into()),
                        content,
                        enabled: Some(enabled),
                        tags: None,
                    }
                ));
            }
            TasksWorkspaceAction::ToggleSkillEnabled { name, enabled } => {
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.patch_skill_for_bot(
                    &f.token,
                    active_bot_id,
                    &name,
                    &json!({ "enabled": enabled })
                ));
            }
            TasksWorkspaceAction::ApproveSkill(name) => {
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.approve_skill_for_bot(
                    &f.token,
                    active_bot_id,
                    &name
                ));
            }
            TasksWorkspaceAction::DeleteSkill(name) => {
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.delete_skill_for_bot(
                    &f.token,
                    active_bot_id,
                    &name
                ));
            }
            TasksWorkspaceAction::LearnSkillFromSession(name) => {
                let cmd = if name.trim().is_empty() {
                    "/learn".to_string()
                } else {
                    format!("/learn {}", name.trim())
                };
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let res = fence
                        .client
                        .hermes
                        .run_command(
                            &fence.token,
                            &HermesCommandRequest {
                                command: cmd,
                                session_id: active_session,
                                chat_id: active_chat.map(|id| id as i64),
                                bot_id: active_bot_id,
                            },
                        )
                        .await;
                    let _ = weak.update(app, |s, cx| {
                        if !fence.is_valid(s) {
                            return;
                        }
                        if let Ok(r) = res {
                            s.show_non_chat_toast(r.output, 2800, cx);
                        }
                        s.refresh_tasks_and_mcp(cx);
                    });
                })
                .detach();
            }
            TasksWorkspaceAction::ToggleNoBundledSkills(enabled) => {
                self.tasks_workspace.update(cx, |w, w_cx| {
                    w.no_bundled_skills = enabled;
                    w_cx.notify();
                });
                let cmd = if enabled {
                    "/skills no-bundled on".to_string()
                } else {
                    "/skills no-bundled off".to_string()
                };
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.run_command(
                    &f.token,
                    &HermesCommandRequest {
                        command: cmd,
                        session_id: active_session,
                        chat_id: active_chat.map(|id| id as i64),
                        bot_id: active_bot_id,
                    }
                ));
            }
            TasksWorkspaceAction::SaveMemoryRaw { scope, content } => {
                let (mem_md, user_md) = {
                    let w = self.tasks_workspace.read(cx);
                    if scope == "user" {
                        (w.memory_edit_draft.clone(), content.clone())
                    } else {
                        (content.clone(), w.user_edit_draft.clone())
                    }
                };
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let saved = fence
                        .client
                        .hermes
                        .save_memory_for_bot(&fence.token, active_bot_id, &mem_md, Some(&user_md))
                        .await;
                    let updated = match saved {
                        Ok(m) => Ok(m),
                        Err(_) => {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            fence
                                .client
                                .hermes
                                .mutate_memory_for_bot(
                                    &fence.token,
                                    active_bot_id,
                                    &HermesMemoryMutationRequest {
                                        action: "set_raw".into(),
                                        scope: Some(scope),
                                        content: Some(content),
                                        ..Default::default()
                                    },
                                )
                                .await
                        }
                    };
                    let _ = weak.update(app, |s, cx| {
                        if !fence.is_valid(s) {
                            return;
                        }
                        if let Ok(m) = updated {
                            s.tasks_workspace.update(cx, |w, w_cx| {
                                w.sync_memory_state(m);
                                w_cx.notify();
                            });
                            s.show_non_chat_toast(
                                tr_str(
                                    s.active_lang_id(),
                                    "已保存记忆快照",
                                    "Saved MEMORY.md / USER.md",
                                ),
                                2200,
                                cx,
                            );
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            TasksWorkspaceAction::ReloadFrozenSnapshot => {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    if let Ok(m) = fence
                        .client
                        .hermes
                        .get_memory_for_bot(&fence.token, active_bot_id)
                        .await
                    {
                        let _ = weak.update(app, |s, cx| {
                            if !fence.is_valid(s) {
                                return;
                            }
                            s.tasks_workspace.update(cx, |w, w_cx| {
                                w.sync_memory_state(m);
                                w_cx.notify();
                            });
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            TasksWorkspaceAction::SaveSoul(mut soul) => {
                if soul.bot_id.is_none() {
                    soul.bot_id = active_bot_id;
                }
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let res = fence.client.hermes.save_soul(&fence.token, &soul).await;
                    let _ = weak.update(app, |s, cx| {
                        if !fence.is_valid(s) {
                            return;
                        }
                        if let Ok(saved) = res {
                            s.tasks_workspace.update(cx, |w, w_cx| {
                                w.sync_soul_state(saved);
                                w_cx.notify();
                            });
                            s.show_non_chat_toast(
                                tr_str(
                                    s.active_lang_id(),
                                    "已保存 SOUL.md 人格",
                                    "Saved SOUL.md persona",
                                ),
                                2200,
                                cx,
                            );
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            TasksWorkspaceAction::QueryHoncho(query) => spawn_honcho_request(
                fence,
                active_bot_id,
                HermesHonchoRequest {
                    action: Some("query".into()),
                    enabled: None,
                    peer_name: None,
                    note: None,
                    query: Some(query),
                },
                cx,
            ),
            TasksWorkspaceAction::ToggleHoncho(enabled) => spawn_honcho_request(
                fence,
                active_bot_id,
                HermesHonchoRequest {
                    action: Some("toggle".into()),
                    enabled: Some(enabled),
                    peer_name: None,
                    note: None,
                    query: None,
                },
                cx,
            ),
            TasksWorkspaceAction::ToggleToolset { name, enabled } => {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let res = fence
                        .client
                        .hermes
                        .update_toolsets_for_bot(
                            &fence.token,
                            active_bot_id,
                            &HermesUpdateToolsetsRequest {
                                enabled_toolsets: None,
                                toolset: Some(name),
                                enabled: Some(enabled),
                            },
                        )
                        .await;
                    let _ = weak.update(app, |s, cx| {
                        if !fence.is_valid(s) {
                            return;
                        }
                        if let Ok(ts) = res {
                            s.tasks_workspace.update(cx, |w, w_cx| {
                                w.sync_toolsets(ts);
                                w_cx.notify();
                            });
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            TasksWorkspaceAction::ApplyToolsetPreset(preset) => {
                let enabled_toolsets = preset_toolsets_for_name(&preset);
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let res = fence
                        .client
                        .hermes
                        .update_toolsets_for_bot(
                            &fence.token,
                            active_bot_id,
                            &HermesUpdateToolsetsRequest {
                                enabled_toolsets: Some(enabled_toolsets),
                                toolset: None,
                                enabled: None,
                            },
                        )
                        .await;
                    let _ = weak.update(app, |s, cx| {
                        if !fence.is_valid(s) {
                            return;
                        }
                        if let Ok(ts) = res {
                            s.tasks_workspace.update(cx, |w, w_cx| {
                                w.sync_toolsets(ts);
                                w_cx.notify();
                            });
                        }
                        s.show_non_chat_toast(format!("Applied preset: {}", preset), 2200, cx);
                        cx.notify();
                    });
                })
                .detach();
            }
            TasksWorkspaceAction::SetTerminalBackend(backend) => {
                self.tasks_workspace.update(cx, |w, w_cx| {
                    w.terminal_backend = backend.clone();
                    w_cx.notify();
                });
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let _ = fence
                        .client
                        .hermes
                        .run_command(
                            &fence.token,
                            &HermesCommandRequest {
                                command: format!("/terminal backend {}", backend),
                                session_id: active_session,
                                chat_id: active_chat.map(|id| id as i64),
                                bot_id: active_bot_id,
                            },
                        )
                        .await;
                    let _ = weak.update(app, |s, cx| {
                        if !fence.is_valid(s) {
                            return;
                        }
                        s.show_non_chat_toast(format!("Terminal backend: {}", backend), 2000, cx);
                        cx.notify();
                    });
                })
                .detach();
            }
            TasksWorkspaceAction::PollTerminalProcesses => {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    if let Ok(procs) = fence
                        .client
                        .hermes
                        .terminal_processes_for_bot(&fence.token, active_bot_id)
                        .await
                    {
                        let _ = weak.update(app, |s, cx| {
                            if !fence.is_valid(s) {
                                return;
                            }
                            s.tasks_workspace.update(cx, |w, w_cx| {
                                w.sync_terminal_processes(procs);
                                w_cx.notify();
                            });
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            TasksWorkspaceAction::KillTerminalProcess(process_id) => {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let _ = fence
                        .client
                        .hermes
                        .run_command(
                            &fence.token,
                            &HermesCommandRequest {
                                command: format!("/process kill {}", process_id),
                                session_id: active_session,
                                chat_id: active_chat.map(|id| id as i64),
                                bot_id: active_bot_id,
                            },
                        )
                        .await;
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    if let Ok(procs) = fence
                        .client
                        .hermes
                        .terminal_processes_for_bot(&fence.token, active_bot_id)
                        .await
                    {
                        let _ = weak.update(app, |s, cx| {
                            if !fence.is_valid(s) {
                                return;
                            }
                            s.tasks_workspace.update(cx, |w, w_cx| {
                                w.sync_terminal_processes(procs);
                                w_cx.notify();
                            });
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            TasksWorkspaceAction::SaveCronJob(mut req) => {
                if req.bot_id.is_none() {
                    req.bot_id = active_bot_id;
                }
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.save_cron_for_bot(
                    &f.token,
                    active_bot_id,
                    &req
                ));
            }
            TasksWorkspaceAction::ToggleCronJob { job_id, enabled } => {
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.update_cron_for_bot(
                    &f.token,
                    active_bot_id,
                    &job_id,
                    &json!({ "enabled": enabled })
                ));
            }
            TasksWorkspaceAction::RunCronNow(job_id)
            | TasksWorkspaceAction::RunWorkflowOrCron {
                id: job_id,
                is_local_workflow: false,
            }
            | TasksWorkspaceAction::DryRunWorkflowOrCron {
                id: job_id,
                is_local_workflow: false,
            } => {
                let job_name = self
                    .tasks_workspace
                    .read(cx)
                    .cron_jobs
                    .iter()
                    .find(|j| j.job_id == job_id)
                    .map(|j| j.name.clone())
                    .unwrap_or_else(|| job_id.clone());
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let res = fence
                        .client
                        .hermes
                        .run_cron_for_bot(&fence.token, active_bot_id, &job_id)
                        .await;
                    let _ = weak.update(app, |s, cx| {
                        if !fence.is_valid(s) {
                            return;
                        }
                        let (status, summary) = match res {
                            Ok(v) => {
                                let status_str = v
                                    .get("status")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("completed")
                                    .to_string();
                                let detail = v
                                    .get("response_text")
                                    .or_else(|| v.get("output_preview"))
                                    .or_else(|| v.get("summary"))
                                    .or_else(|| v.get("output"))
                                    .or_else(|| v.get("error"))
                                    .and_then(|x| x.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| v.to_string());
                                (status_str, detail)
                            }
                            Err(e) => ("error".to_string(), e.to_string()),
                        };
                        s.tasks_workspace.update(cx, |w, w_cx| {
                            w.record_cron_history(CronHistoryEntry {
                                job_id,
                                job_name: job_name.clone(),
                                status,
                                summary: summary.clone(),
                                ran_at_ms: chrono::Utc::now().timestamp_millis(),
                            });
                            w_cx.notify();
                        });
                        s.show_non_chat_toast(format!("{}: {}", job_name, summary), 2600, cx);
                        s.refresh_tasks_and_mcp(cx);
                    });
                })
                .detach();
            }
            TasksWorkspaceAction::ToggleWorkflowOrCron {
                id,
                enabled,
                is_local_workflow: false,
            } => {
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.update_cron_for_bot(
                    &f.token,
                    active_bot_id,
                    &id,
                    &json!({ "enabled": enabled })
                ));
            }
            TasksWorkspaceAction::DeleteCronJob(job_id)
            | TasksWorkspaceAction::DeleteWorkflowOrCron {
                id: job_id,
                is_local_workflow: false,
            } => {
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.delete_cron_for_bot(
                    &f.token,
                    active_bot_id,
                    &job_id
                ));
            }
            TasksWorkspaceAction::DryRunWorkflowOrCron {
                is_local_workflow: true,
                ..
            }
            | TasksWorkspaceAction::RunWorkflowOrCron {
                is_local_workflow: true,
                ..
            }
            | TasksWorkspaceAction::ToggleWorkflowOrCron {
                is_local_workflow: true,
                ..
            }
            | TasksWorkspaceAction::DeleteWorkflowOrCron {
                is_local_workflow: true,
                ..
            }
            | TasksWorkspaceAction::ResumeWorkflowCheckpoint { .. } => {}
            TasksWorkspaceAction::SaveHeartbeat(mut cfg) => {
                if cfg.bot_id.is_none() {
                    cfg.bot_id = active_bot_id;
                }
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    if let Ok(saved) = fence
                        .client
                        .hermes
                        .save_heartbeat_for_bot(&fence.token, active_bot_id, &cfg)
                        .await
                    {
                        let _ = weak.update(app, |s, cx| {
                            if !fence.is_valid(s) {
                                return;
                            }
                            s.tasks_workspace.update(cx, |w, w_cx| {
                                w.sync_heartbeat(saved);
                                w_cx.notify();
                            });
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            TasksWorkspaceAction::SearchSessions(query) => {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    if let Ok(hits) = fence
                        .client
                        .hermes
                        .search_sessions(
                            &fence.token,
                            &HermesSessionSearchRequest {
                                query,
                                limit: Some(30),
                            },
                        )
                        .await
                    {
                        let _ = weak.update(app, |s, cx| {
                            if !fence.is_valid(s) {
                                return;
                            }
                            s.tasks_workspace.update(cx, |w, w_cx| {
                                w.sync_session_search_hits(hits);
                                w_cx.notify();
                            });
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            TasksWorkspaceAction::BranchSession(session_id) => {
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.branch_session(
                    &f.token,
                    &session_id,
                    &HermesSessionBranchRequest {
                        branch_name: Some("studio-branch".into()),
                        from_turn_id: None,
                    },
                ));
            }
            TasksWorkspaceAction::CompressSession(session_id) => {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let _ = fence
                        .client
                        .hermes
                        .compress_session(&fence.token, &session_id)
                        .await;
                    let _ = weak.update(app, |s, cx| {
                        if !fence.is_valid(s) {
                            return;
                        }
                        s.show_non_chat_toast("Session compressed", 2200, cx);
                        s.refresh_tasks_and_mcp(cx);
                    });
                })
                .detach();
            }
            TasksWorkspaceAction::ExportSession { session_id, format } => {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    if let Ok(exp) = fence
                        .client
                        .hermes
                        .export_session(&fence.token, &session_id, Some(&format))
                        .await
                    {
                        let _ = weak.update(app, |s, cx| {
                            if !fence.is_valid(s) {
                                return;
                            }
                            s.tasks_workspace.update(cx, |w, w_cx| {
                                w.sync_session_export(exp);
                                w_cx.notify();
                            });
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            TasksWorkspaceAction::RollbackSession(session_id) => {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let res = fence
                        .client
                        .hermes
                        .rollback_turn(
                            &fence.token,
                            &HermesRollbackRequest {
                                session_id,
                                turn_id: None,
                                steps: Some(1),
                            },
                        )
                        .await;
                    let _ = weak.update(app, |s, cx| {
                        if !fence.is_valid(s) {
                            return;
                        }
                        if let Ok(rb) = res {
                            s.show_non_chat_toast(rb.message, 2600, cx);
                        }
                        s.refresh_tasks_and_mcp(cx);
                    });
                })
                .detach();
            }
            TasksWorkspaceAction::SetApiMode(mode) => {
                let provider_id = self
                    .tasks_workspace
                    .read(cx)
                    .providers
                    .iter()
                    .find(|p| p.is_active)
                    .or_else(|| self.tasks_workspace.read(cx).providers.first())
                    .map(|p| p.provider_id.clone())
                    .unwrap_or_else(|| "default".to_string());
                self.tasks_workspace.update(cx, |w, w_cx| {
                    w.active_api_mode = mode.clone();
                    w_cx.notify();
                });
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let _ = fence
                        .client
                        .hermes
                        .save_provider(
                            &fence.token,
                            &HermesSaveProviderRequest {
                                provider_id,
                                api_mode: Some(mode.clone()),
                                set_active: Some(true),
                                ..Default::default()
                            },
                        )
                        .await;
                    let _ = weak.update(app, |s, cx| {
                        if !fence.is_valid(s) {
                            return;
                        }
                        s.show_non_chat_toast(format!("API Mode: {}", mode), 2200, cx);
                        s.refresh_tasks_and_mcp(cx);
                    });
                })
                .detach();
            }
            TasksWorkspaceAction::SaveProviderConfig(req) => {
                spawn_and_refresh!(cx, fence, |f| f.client.hermes.save_provider(&f.token, &req));
            }
            TasksWorkspaceAction::OpenAiProvidersSettings => {
                self.open_ai_providers_settings(cx);
            }
            TasksWorkspaceAction::ScanMagpieSubscriptions => {
                self.run_magpie_subscription_scan(cx);
            }
            TasksWorkspaceAction::ProbeMagpieProvider(pid) => {
                self.run_magpie_probe(pid, None, cx);
            }
        }
    }
}
