//! Hermes Studio, ACP Tasks, MCP tools, Cron, Memory, and Provider state synchronization.

use std::sync::Arc;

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
    CronHistoryEntry, ProactiveCommitmentItem, ScheduledWorkflowItem, TasksWorkspaceAction,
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

fn extract_display_text_from_json(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        serde_json::Value::Object(map) => {
            for key in [
                "response_text",
                "text",
                "answer",
                "summary",
                "message",
                "stdout",
            ] {
                if let Some(serde_json::Value::String(s)) = map.get(key) {
                    let t = s.trim();
                    if !t.is_empty() {
                        return Some(t.to_string());
                    }
                }
            }
            for nested_key in ["script", "browser", "computer", "extracted", "outputs", "result"] {
                if let Some(nested) = map.get(nested_key) {
                    if let Some(found) = extract_display_text_from_json(nested) {
                        return Some(found);
                    }
                }
            }
            serde_json::to_string(val).ok().filter(|s| s != "{}")
        }
        other => serde_json::to_string(other).ok(),
    }
}

fn extract_run_output_preview(run: &fabushi_harness::WorkflowRunState) -> Option<String> {
    if let Some(ref cp) = run.pending_takeover {
        return Some(format!("Takeover: {}", cp.reason));
    }
    if let Some(ref reason) = run.pending_approval_reason {
        return Some(format!("Approval: {reason}"));
    }
    if let Some(ref err) = run.last_error {
        return Some(format!("Error: {err}"));
    }
    if let Some(last_trace) = run
        .traces
        .iter()
        .rev()
        .find(|t| t.node_kind != "trigger" && t.status != "skipped")
    {
        if let Some(ref stdout) = last_trace.stdout_preview {
            let trimmed = stdout.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.chars().take(200).collect());
            }
        }
        if let Some(ref out) = last_trace.output {
            if let Some(text) = extract_display_text_from_json(out) {
                return Some(text.chars().take(200).collect());
            }
        }
    }
    None
}

fn summarize_workflow_run_state(run: &fabushi_harness::WorkflowRunState) -> String {
    let mode_tag = if run.dry_run { "Dry-Run" } else { "Live" };
    let dur_ms = run
        .finished_at_ms
        .map(|end| end.saturating_sub(run.started_at_ms).max(0) as u64);
    let mut parts = match dur_ms {
        Some(ms) => vec![format!("{mode_tag} · {} Token · {ms}ms", run.llm_tokens_used)],
        None => vec![format!("{mode_tag} · {} Token", run.llm_tokens_used)],
    };
    if let Some(preview) = extract_run_output_preview(run) {
        parts.push(preview);
    }
    parts.join(" · ")
}

fn summarize_workflow_run_report(report: &fabushi_harness::WorkflowRunReport) -> String {
    let mode_tag = if report.dry_run { "Dry-Run" } else { "Live" };
    let head = format!(
        "{} · {} · {} Token · {}ms",
        report.runtime, mode_tag, report.llm_tokens_used, report.duration_ms
    );
    let body = fabushi_harness::summarize_workflow_report(report);
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed.starts_with(&report.runtime) {
        head
    } else {
        let clipped: String = trimmed.chars().take(220).collect();
        format!("{head} · {clipped}")
    }
}

fn parse_duration_secs_shorthand(raw: &str) -> Option<u64> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(n) = trimmed.strip_suffix('s') {
        return n.trim().parse::<u64>().ok().filter(|&v| v > 0);
    }
    if let Some(n) = trimmed.strip_suffix('m') {
        return n
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&v| v > 0)
            .map(|v| v.saturating_mul(60));
    }
    if let Some(n) = trimmed.strip_suffix('h') {
        return n
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&v| v > 0)
            .map(|v| v.saturating_mul(3600));
    }
    if let Some(n) = trimmed.strip_suffix('d') {
        return n
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&v| v > 0)
            .map(|v| v.saturating_mul(86_400));
    }
    trimmed.parse::<u64>().ok().filter(|&v| v > 0)
}

fn parse_desktop_schedule_input(
    raw: &str,
    timezone: &str,
) -> Result<Option<fabushi_harness::ScheduleSpec>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("manual") {
        return Ok(None);
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("in:")
        .or_else(|| lower.strip_prefix("delay:"))
    {
        let secs = parse_duration_secs_shorthand(rest).ok_or_else(|| {
            format!("Invalid delay duration `{trimmed}` (expected e.g. `in:60s`, `in:5m`, `in:1h`)")
        })?;
        return Ok(Some(fabushi_harness::ScheduleSpec::after_secs(secs)));
    }
    if let Some(rest) = lower.strip_prefix("every:") {
        let secs = parse_duration_secs_shorthand(rest).ok_or_else(|| {
            format!("Invalid interval `{trimmed}` (expected e.g. `every:15m` or `every:300s`)")
        })?;
        let every_ms = i64::try_from(secs.saturating_mul(1000)).unwrap_or(i64::MAX);
        let first_run_at_ms = chrono::Utc::now()
            .timestamp_millis()
            .saturating_add(every_ms);
        return Ok(Some(fabushi_harness::ScheduleSpec::Interval {
            every_ms,
            first_run_at_ms,
        }));
    }
    if let Some(every_ms) = fabushi_harness::parse_every_interval_ms(trimmed) {
        let first_run_at_ms = chrono::Utc::now()
            .timestamp_millis()
            .saturating_add(every_ms);
        return Ok(Some(fabushi_harness::ScheduleSpec::Interval {
            every_ms,
            first_run_at_ms,
        }));
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        return Ok(Some(fabushi_harness::ScheduleSpec::OnceAt {
            run_at_ms: dt.timestamp_millis(),
        }));
    }
    let tz = (!timezone.trim().is_empty()).then(|| timezone.trim().to_string());
    let spec = fabushi_harness::ScheduleSpec::Cron {
        expression: trimmed.to_string(),
        timezone: tz,
    };
    fabushi_harness::validate_schedule_spec(&spec).map_err(|e| e.to_string())?;
    Ok(Some(spec))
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
            let has_computer_op = rec.workflow.has_computer_script();
            let has_browser_op = rec.workflow.has_browser_script();
            let has_ai_step = rec.workflow.has_ai_step();
            let is_zero_token = rec.mode.is_strictly_zero_token() && !has_ai_step;

            let mode_label = match (rec.mode, has_computer_op, has_browser_op) {
                (fabushi_harness::WorkflowExecutionMode::HybridWorkflow, _, _) => if is_zh {
                    "混合工作流"
                } else {
                    "Hybrid Workflow"
                },
                (fabushi_harness::WorkflowExecutionMode::AiPrompt, _, _) => if is_zh {
                    "AI 定时"
                } else {
                    "AI Scheduled"
                },
                (_, true, _) => if is_zh {
                    "电脑/软件工作流 · 0 Token"
                } else {
                    "Computer/App Workflow · 0 Token"
                },
                (_, false, true) => if is_zh {
                    "浏览器工作流 · 0 Token"
                } else {
                    "Browser Workflow · 0 Token"
                },
                (fabushi_harness::WorkflowExecutionMode::ZeroTokenScript, false, false) => {
                    if is_zh {
                        "纯脚本 · 0 Token"
                    } else {
                        "Pure Script · 0 Token"
                    }
                }
                (fabushi_harness::WorkflowExecutionMode::ZeroTokenWorkflow, false, false) => {
                    if is_zh {
                        "纯工作流 · 0 Token"
                    } else {
                        "Pure Workflow · 0 Token"
                    }
                }
            }
            .to_string();

            let sched_tz = match &rec.schedule {
                Some(fabushi_harness::ScheduleSpec::Cron { timezone, .. }) => {
                    timezone.as_deref().filter(|s| !s.trim().is_empty())
                }
                _ => None,
            };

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
                    let formatted = fabushi_harness::format_schedule_timestamp(*run_at_ms, None)
                        .unwrap_or_else(|_| format!("at {run_at_ms}ms"));
                    if is_zh {
                        format!("单次定时 ({formatted})")
                    } else {
                        format!("One-shot ({formatted})")
                    }
                }
                None => if is_zh { "仅手动触发" } else { "Manual only" }.to_string(),
            };

            let next_run_label = if rec.enabled {
                let job_id = format!("wfjob_{}", rec.workflow_id);
                svc.scheduler()
                    .get_job(&job_id)
                    .ok()
                    .flatten()
                    .and_then(|job| job.next_run_at_ms)
                    .and_then(|ms| fabushi_harness::format_schedule_timestamp(ms, sched_tz).ok())
                    .or_else(|| {
                        rec.schedule.as_ref().and_then(|spec| {
                            svc.preview_schedule(spec, 1)
                                .ok()
                                .and_then(|list| list.into_iter().next())
                                .map(|p| p.rfc3339)
                        })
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
            } else if rec.last_run_status == Some(fabushi_harness::WorkflowRunStatus::Skipped) {
                if is_zh { "无变化跳过" } else { "Skipped (No-Op)" }
            } else {
                if is_zh { "运行中" } else { "Active" }
            }
            .to_string();

            let last_run_status = latest_run
                .map(|r| r.status.as_str().to_string())
                .or_else(|| rec.last_run_status.map(|s| s.as_str().to_string()));
            let last_run_duration_ms = latest_run.and_then(|r| {
                r.finished_at_ms
                    .map(|end| end.saturating_sub(r.started_at_ms).max(0) as u64)
            });
            let last_run_tokens = latest_run.map(|r| r.llm_tokens_used);
            let last_run_summary = latest_run.and_then(extract_run_output_preview);

            items.push(ScheduledWorkflowItem {
                id: rec.workflow_id.clone(),
                name: rec.name.clone(),
                mode_label,
                is_zero_token,
                schedule_label,
                next_run_label,
                status_label,
                enabled: rec.enabled,
                is_local_workflow: true,
                deliver_to_chat: rec.deliver_to_chat,
                target_chat_id: rec.target_chat_id,
                last_run_status,
                last_run_duration_ms,
                last_run_tokens,
                last_run_summary,
                pending_checkpoint_run_id: pending_cp_run_id,
                pending_checkpoint_reason: pending_cp_reason,
                source_plugin_app_id: rec.source_plugin_app_id.clone(),
                has_plugin_ui: rec.has_plugin_ui,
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

        let proactive_svc = Arc::clone(self.ensure_fabushi_harness().proactive_service());
        let active_commitments = proactive_svc
            .list_commitments(None, false, 50)
            .unwrap_or_default();
        let proactive_items: Vec<ProactiveCommitmentItem> = active_commitments
            .into_iter()
            .map(|c| {
                let kind_label = match c.kind {
                    fabushi_harness::CommitmentKind::WatchJob => {
                        if is_zh { "长任务盯守" } else { "Watch Job" }
                    }
                    fabushi_harness::CommitmentKind::FollowUp => {
                        if is_zh { "事项跟进" } else { "Follow-Up" }
                    }
                    fabushi_harness::CommitmentKind::Reminder => {
                        if is_zh { "定时提醒" } else { "Reminder" }
                    }
                    fabushi_harness::CommitmentKind::Routine => {
                        if is_zh { "周期例行" } else { "Routine" }
                    }
                    fabushi_harness::CommitmentKind::AmbientGoal => {
                        if is_zh { "长期关注" } else { "Ambient Goal" }
                    }
                }
                .to_string();
                let next_check_label =
                    fabushi_harness::format_schedule_timestamp(c.next_check_at_ms, None)
                        .unwrap_or_else(|_| format!("{}ms", c.next_check_at_ms));
                ProactiveCommitmentItem {
                    id: c.id,
                    bot_id: c.bot_id,
                    title: c.title,
                    goal: c.goal,
                    kind_label,
                    status: c.status.as_str().to_string(),
                    probe_kind: c.probe.kind.as_str().to_string(),
                    probe_target: c.probe.target,
                    next_check_label,
                    last_summary: c.last_summary,
                    check_count: c.check_count,
                    max_checks: c.max_checks,
                    priority: c.priority,
                }
            })
            .collect();
        let budget_bot_key = self
            .active_chat_bot_id(cx)
            .filter(|&id| id > 0)
            .map(|id| id.to_string())
            .unwrap_or_else(|| "777000".to_string());
        let budget_summary = proactive_svc.get_budget_snapshot(&budget_bot_key).ok().map(|b| {
            if is_zh {
                let quiet_tag = if b.quiet_hours_active { " · 勿扰中" } else { "" };
                format!(
                    "今日预算：Token {}/{} · 主动对话 {}/{} · 动态 {}/{}{}",
                    b.tokens_used,
                    b.tokens_cap,
                    b.chat_nudges_used,
                    b.chat_nudges_cap,
                    b.moments_used,
                    b.moments_cap,
                    quiet_tag
                )
            } else {
                let quiet_tag = if b.quiet_hours_active { " · Quiet Hours" } else { "" };
                format!(
                    "Today: Tokens {}/{} · Chat {}/{} · Moments {}/{}{}",
                    b.tokens_used,
                    b.tokens_cap,
                    b.chat_nudges_used,
                    b.chat_nudges_cap,
                    b.moments_used,
                    b.moments_cap,
                    quiet_tag
                )
            }
        });

        self.tasks_workspace.update(cx, |w, w_cx| {
            w.sync_scheduled_workflows(items);
            w.sync_proactive_commitments(proactive_items, budget_summary);
            if !history.is_empty() {
                w.sync_cron_history(history);
            }
            w_cx.notify();
        });
        if let Some(ws) = self.openbot_workspace.clone() {
            let lang = self.active_lang_id().to_string();
            ws.update(cx, |w, wcx| {
                w.automations_studio.hydrate_from_service(&svc, &lang);
                wcx.notify();
            });
        }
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
            TasksWorkspaceAction::CreateLocalScheduledWorkflow {
                name,
                mode,
                schedule,
                timezone,
                content,
                target_chat_id,
                deliver_to_chat,
            } => {
                self.create_local_scheduled_workflow(
                    name,
                    mode,
                    schedule,
                    timezone,
                    content,
                    target_chat_id,
                    deliver_to_chat,
                    cx,
                );
                return;
            }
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
            TasksWorkspaceAction::CheckProactiveCommitmentNow(id) => {
                let is_zh = self.active_lang_id().starts_with("zh");
                let proactive_svc = Arc::clone(self.ensure_fabushi_harness().proactive_service());
                let rt_handle = self.client.runtime().handle().clone();
                self.show_non_chat_toast(
                    tr_str(
                        self.active_lang_id(),
                        "正在立即检查跟进状态…",
                        "Checking proactive commitment…",
                    ),
                    2000,
                    cx,
                );
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let (tx, rx) = futures::channel::oneshot::channel();
                    rt_handle.spawn(async move {
                        let res = proactive_svc.evaluate_commitment_now(&id).await;
                        let _ = tx.send(res);
                    });
                    let Ok(res) = rx.await else {
                        return;
                    };
                    let _ = weak.update(app, |s, cx| {
                        s.sync_local_workflows_to_tasks_workspace(cx);
                        if let Some(cw) = s.community_workspace.clone() {
                            cw.update(cx, |w, wcx| w.refresh_butler_status(wcx));
                        }
                        let msg = match res {
                            Ok(report) => {
                                if is_zh {
                                    format!(
                                        "「{}」检查完成（{} · Tier {}）",
                                        report.commitment.title,
                                        report.outcome_kind,
                                        report.tier_reached
                                    )
                                } else {
                                    format!(
                                        "Checked \"{}\" ({} · Tier {})",
                                        report.commitment.title,
                                        report.outcome_kind,
                                        report.tier_reached
                                    )
                                }
                            }
                            Err(err) => {
                                if is_zh {
                                    format!("检查失败：{err}")
                                } else {
                                    format!("Check failed: {err}")
                                }
                            }
                        };
                        s.show_non_chat_toast(msg, 2800, cx);
                        cx.notify();
                    });
                })
                .detach();
                return;
            }
            TasksWorkspaceAction::SnoozeProactiveCommitment { id, duration_secs } => {
                let is_zh = self.active_lang_id().starts_with("zh");
                let proactive_svc = Arc::clone(self.ensure_fabushi_harness().proactive_service());
                match proactive_svc.snooze_commitment(&id, duration_secs) {
                    Ok(cmt) => {
                        let _ = proactive_svc.record_feedback(
                            &cmt.bot_id,
                            Some(&cmt.id),
                            None,
                            cmt.coalesce_key.as_deref(),
                            fabushi_harness::ProactiveFeedbackKind::Snoozed,
                            None,
                        );
                        let msg = if is_zh {
                            format!("已将「{}」延后 1 小时再检查", cmt.title)
                        } else {
                            format!("Snoozed \"{}\" for 1 hour", cmt.title)
                        };
                        self.show_non_chat_toast(msg, 2400, cx);
                    }
                    Err(err) => {
                        self.show_non_chat_toast(format!("Snooze failed: {err}"), 2800, cx);
                    }
                }
                self.sync_local_workflows_to_tasks_workspace(cx);
                if let Some(cw) = self.community_workspace.clone() {
                    cw.update(cx, |w, wcx| w.refresh_butler_status(wcx));
                }
                return;
            }
            TasksWorkspaceAction::CancelProactiveCommitment(id) => {
                let is_zh = self.active_lang_id().starts_with("zh");
                let proactive_svc = Arc::clone(self.ensure_fabushi_harness().proactive_service());
                match proactive_svc.cancel_commitment(&id) {
                    Ok(cmt) => {
                        let _ = proactive_svc.record_feedback(
                            &cmt.bot_id,
                            Some(&cmt.id),
                            None,
                            cmt.coalesce_key.as_deref(),
                            fabushi_harness::ProactiveFeedbackKind::Dismissed,
                            None,
                        );
                        let msg = if is_zh {
                            format!("已取消跟进计划「{}」", cmt.title)
                        } else {
                            format!("Cancelled proactive commitment \"{}\"", cmt.title)
                        };
                        self.show_non_chat_toast(msg, 2400, cx);
                    }
                    Err(err) => {
                        self.show_non_chat_toast(format!("Cancel failed: {err}"), 2800, cx);
                    }
                }
                self.sync_local_workflows_to_tasks_workspace(cx);
                if let Some(cw) = self.community_workspace.clone() {
                    cw.update(cx, |w, wcx| w.refresh_butler_status(wcx));
                }
                return;
            }
            TasksWorkspaceAction::OpenAutomationsStudio { workflow_id: _ } => {
                self.open_marketplace_tab(
                    crate::views::content_hub::MarketplaceNavTab::Plugins,
                    cx,
                );
                return;
            }
            TasksWorkspaceAction::OpenPluginApp(app_id) => {
                let _ = self.launch_installed_fapp_offline(&app_id, cx);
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

    #[allow(clippy::too_many_arguments)]
    fn create_local_scheduled_workflow(
        &mut self,
        name: String,
        mode: String,
        schedule_raw: String,
        timezone: String,
        content: String,
        target_chat_id: Option<i64>,
        deliver_to_chat: bool,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let schedule = match parse_desktop_schedule_input(&schedule_raw, &timezone) {
            Ok(spec) => spec,
            Err(err) => {
                self.tasks_workspace.update(cx, |w, w_cx| {
                    w.set_loading(false, Some(err.clone()));
                    w_cx.notify();
                });
                self.show_non_chat_toast(err, 3200, cx);
                return;
            }
        };

        let resolved_chat = target_chat_id.or_else(|| {
            deliver_to_chat
                .then(|| {
                    resolve_active_target_chat_id(
                        self.stage.read(cx).active_chat_id,
                        self.sidebar.read(cx).active_chat_id,
                    )
                    .map(|cid| cid as i64)
                })
                .flatten()
        });
        let owner_bot_id = self.active_chat_bot_id(cx).map(|id| id.to_string());
        let owner_user_id = self.session_sync.user_id.map(|id| id.to_string());
        let misfire_policy = fabushi_harness::MisfirePolicy::RunOnceOnWake {
            misfire_grace_secs: None,
        };
        let svc = self.ensure_fabushi_harness().workflow_service();

        let create_res: Result<fabushi_harness::WorkflowRecord, String> = match mode.as_str() {
            "zero_token_script" => {
                let (interp, code) =
                    crate::views::app_shell::workflow_executors::parse_prefixed_script(&content)
                        .unwrap_or_else(|| ("sh".to_string(), content.clone()));
                svc.create_quick_script_workflow(fabushi_harness::QuickScriptWorkflowRequest {
                    workflow_id: None,
                    name: name.clone(),
                    description: format!("Desktop 0-Token scheduled script: {name}"),
                    owner_bot_id,
                    owner_user_id,
                    target_chat_id: resolved_chat,
                    deliver_to_chat,
                    interpreter: Some(interp),
                    inline_script: Some(code),
                    program: None,
                    args: Vec::new(),
                    cwd: None,
                    env: std::collections::BTreeMap::new(),
                    timeout_secs: Some(60),
                    schedule,
                    misfire_policy,
                    enabled: true,
                })
                .map_err(|e| e.to_string())
            }
            "computer_script" => {
                let trimmed = content.trim();
                let app_res: Result<fabushi_harness::ComputerScriptApp, String> =
                    if trimmed.starts_with('{') {
                        serde_json::from_str::<fabushi_harness::ComputerScriptApp>(trimmed)
                            .map_err(|e| format!("Invalid ComputerScriptApp JSON: {e}"))
                    } else if trimmed.starts_with('[') {
                        serde_json::from_str::<Vec<fabushi_harness::ComputerStep>>(trimmed)
                            .map_err(|e| format!("Invalid ComputerStep[] JSON: {e}"))
                            .map(|steps| fabushi_harness::ComputerScriptApp {
                                schema_version: fabushi_harness::COMPUTER_SCRIPT_SCHEMA_VERSION,
                                app_id: format!("cua_{}", uuid::Uuid::new_v4().simple()),
                                slug: "desktop-computer-workflow".to_string(),
                                name: name.clone(),
                                version: "1.0.0".to_string(),
                                description: format!("Desktop 0-Token computer workflow: {name}"),
                                target_app: None,
                                target_bundle_id: None,
                                computer_node_id: None,
                                background_preferred: true,
                                parameters: Vec::new(),
                                steps,
                                source_trace_summary: None,
                            })
                    } else {
                        Ok(fabushi_harness::ComputerScriptApp {
                            schema_version: fabushi_harness::COMPUTER_SCRIPT_SCHEMA_VERSION,
                            app_id: format!("cua_{}", uuid::Uuid::new_v4().simple()),
                            slug: "desktop-computer-workflow".to_string(),
                            name: name.clone(),
                            version: "1.0.0".to_string(),
                            description: format!("Desktop 0-Token computer workflow: {name}"),
                            target_app: Some(trimmed.to_string()),
                            target_bundle_id: None,
                            computer_node_id: None,
                            background_preferred: true,
                            parameters: Vec::new(),
                            steps: vec![fabushi_harness::ComputerStep::FocusApp {
                                app_name: trimmed.to_string(),
                                window_title: None,
                            }],
                            source_trace_summary: None,
                        })
                    };
                app_res.and_then(|app| {
                    svc.create_computer_script_workflow(
                        fabushi_harness::QuickComputerWorkflowRequest {
                            workflow_id: None,
                            name: name.clone(),
                            description: format!("Desktop 0-Token computer workflow: {name}"),
                            owner_bot_id,
                            owner_user_id,
                            target_chat_id: resolved_chat,
                            deliver_to_chat,
                            app,
                            params: std::collections::BTreeMap::new(),
                            auto_checkpoint_on_blocked: true,
                            schedule,
                            misfire_policy,
                            enabled: true,
                        },
                    )
                    .map_err(|e| e.to_string())
                })
            }
            _ => {
                let wf_id = format!("wf_{}", uuid::Uuid::new_v4().simple());
                let trigger_src = if schedule.is_some() {
                    "schedule"
                } else {
                    "manual"
                };
                let workflow = fabushi_harness::DurableWorkflow::ai_prompt(
                    wf_id,
                    name.clone(),
                    trigger_src,
                    content,
                    None,
                    None,
                );
                svc.create_workflow(fabushi_harness::CreateWorkflowInput {
                    owner_bot_id,
                    owner_user_id,
                    target_chat_id: resolved_chat,
                    deliver_to_chat,
                    mode: fabushi_harness::WorkflowExecutionMode::AiPrompt,
                    workflow,
                    schedule,
                    misfire_policy,
                    enabled: true,
                    source_plugin_app_id: None,
                    source_plugin_automation_id: None,
                    has_plugin_ui: false,
                })
                .map_err(|e| e.to_string())
            }
        };

        match create_res {
            Ok(rec) => {
                self.tasks_workspace.update(cx, |w, w_cx| {
                    w.set_loading(false, None);
                    w_cx.notify();
                });
                self.ensure_workflow_event_sink_and_scheduler(cx);
                self.sync_local_workflows_to_tasks_workspace(cx);
                let msg = if is_zh {
                    format!("已创建并启用定时工作流：{}", rec.name)
                } else {
                    format!("Created & scheduled workflow: {}", rec.name)
                };
                self.show_non_chat_toast(msg, 2600, cx);
            }
            Err(err) => {
                self.tasks_workspace.update(cx, |w, w_cx| {
                    w.set_loading(false, Some(err.clone()));
                    w_cx.notify();
                });
                self.show_non_chat_toast(
                    if is_zh {
                        format!("创建工作流失败：{err}")
                    } else {
                        format!("Failed to create workflow: {err}")
                    },
                    3400,
                    cx,
                );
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
                s.sync_local_workflows_to_tasks_workspace(cx);
                let summary = match res {
                    Ok(Ok(report)) => summarize_workflow_run_report(&report),
                    Ok(Err(e)) => {
                        let msg = e.to_string();
                        s.tasks_workspace.update(cx, |w, w_cx| {
                            w.record_cron_history(CronHistoryEntry {
                                job_id: workflow_id.clone(),
                                job_name: wf_name.clone(),
                                status: "error".to_string(),
                                summary: msg.clone(),
                                ran_at_ms: chrono::Utc::now().timestamp_millis(),
                            });
                            w_cx.notify();
                        });
                        msg
                    }
                    Err(e) => {
                        let msg = format!("Task join error: {e}");
                        s.tasks_workspace.update(cx, |w, w_cx| {
                            w.record_cron_history(CronHistoryEntry {
                                job_id: workflow_id.clone(),
                                job_name: wf_name.clone(),
                                status: "error".to_string(),
                                summary: msg.clone(),
                                ran_at_ms: chrono::Utc::now().timestamp_millis(),
                            });
                            w_cx.notify();
                        });
                        msg
                    }
                };
                s.show_non_chat_toast(format!("{wf_name}: {summary}"), 3200, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn spawn_local_workflow_checkpoint_resume(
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
                s.sync_local_workflows_to_tasks_workspace(cx);
                let summary = match res {
                    Ok(Ok(report)) => summarize_workflow_run_report(&report),
                    Ok(Err(e)) => {
                        let msg = e.to_string();
                        s.tasks_workspace.update(cx, |w, w_cx| {
                            w.record_cron_history(CronHistoryEntry {
                                job_id: workflow_id.clone(),
                                job_name: workflow_id.clone(),
                                status: "error".to_string(),
                                summary: msg.clone(),
                                ran_at_ms: chrono::Utc::now().timestamp_millis(),
                            });
                            w_cx.notify();
                        });
                        msg
                    }
                    Err(e) => {
                        let msg = format!("Task join error: {e}");
                        s.tasks_workspace.update(cx, |w, w_cx| {
                            w.record_cron_history(CronHistoryEntry {
                                job_id: workflow_id.clone(),
                                job_name: workflow_id.clone(),
                                status: "error".to_string(),
                                summary: msg.clone(),
                                ran_at_ms: chrono::Utc::now().timestamp_millis(),
                            });
                            w_cx.notify();
                        });
                        msg
                    }
                };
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
            | TasksWorkspaceAction::ResumeWorkflowCheckpoint { .. }
            | TasksWorkspaceAction::CheckProactiveCommitmentNow(_)
            | TasksWorkspaceAction::SnoozeProactiveCommitment { .. }
            | TasksWorkspaceAction::CancelProactiveCommitment(_)
            | TasksWorkspaceAction::CreateLocalScheduledWorkflow { .. }
            | TasksWorkspaceAction::OpenAutomationsStudio { .. }
            | TasksWorkspaceAction::OpenPluginApp(_) => {}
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_desktop_schedule_input_supports_delay_interval_cron_and_rejects_invalid() {
        assert!(parse_desktop_schedule_input("", "UTC").unwrap().is_none());
        assert!(
            parse_desktop_schedule_input("manual", "Asia/Shanghai")
                .unwrap()
                .is_none()
        );

        let delay = parse_desktop_schedule_input("in:90s", "Asia/Shanghai")
            .expect("in:90s valid")
            .expect("some spec");
        assert!(matches!(delay, fabushi_harness::ScheduleSpec::OnceAt { .. }));

        let every = parse_desktop_schedule_input("every:15m", "Asia/Shanghai")
            .expect("every:15m valid")
            .expect("some spec");
        assert!(matches!(
            every,
            fabushi_harness::ScheduleSpec::Interval {
                every_ms: 900_000,
                ..
            }
        ));

        let cron = parse_desktop_schedule_input("0 9 1 * *", "Asia/Shanghai")
            .expect("monthly cron valid")
            .expect("some spec");
        assert_eq!(
            cron,
            fabushi_harness::ScheduleSpec::Cron {
                expression: "0 9 1 * *".to_string(),
                timezone: Some("Asia/Shanghai".to_string()),
            }
        );

        assert!(parse_desktop_schedule_input("not a valid cron", "UTC").is_err());
    }

    #[test]
    fn extract_display_text_prefers_response_text_and_nested_outputs() {
        assert_eq!(
            extract_display_text_from_json(&json!({ "response_text": "Daily briefing ready" })),
            Some("Daily briefing ready".to_string())
        );
        assert_eq!(
            extract_display_text_from_json(&json!({ "computer": { "summary": "Clicked OK" } })),
            Some("Clicked OK".to_string())
        );
        assert_eq!(
            extract_display_text_from_json(&json!({ "script": { "stdout": "tax_ok" } })),
            Some("tax_ok".to_string())
        );
    }
}
