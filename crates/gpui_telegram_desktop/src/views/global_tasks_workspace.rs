use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::net::hermes_client::{
    HermesApprovalDto, HermesCronJobDto, HermesHeartbeatConfigDto, HermesHonchoStateDto,
    HermesKanbanBoardDto, HermesMemoryStateDto, HermesProviderConfigDto, HermesSaveCronRequest,
    HermesSaveProviderRequest, HermesSessionDto, HermesSessionExportResponse, HermesSkillDto,
    HermesSoulDto, HermesStatusDto, HermesTerminalProcessDto, HermesToolsetDto,
    HermesUsageSummaryDto, MagpieStateDto,
};

use crate::components::tool_permission_dock::{PendingToolApproval, ToolApprovalDecision};
use crate::i18n::tr_str;
use crate::theme::assets::{tg_icon, IconName};
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TasksWorkspaceTab {
    #[default]
    Tasks,
    Skills,
    MemorySoul,
    McpTools,
    Cron,
    Sessions,
    Approvals,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StudioInputTarget {
    #[default]
    None,
    NewTask,
    KanbanBoardName,
    KanbanCardTitle,
    SkillSearch,
    SkillEditorName,
    SkillEditorContent,
    SkillLearnName,
    MemoryMarkdown,
    UserMarkdown,
    SoulPersonaName,
    SoulContent,
    HonchoQuery,
    CronName,
    CronSchedule,
    CronTimezone,
    CronPrompt,
    CronTargetChat,
    SessionSearch,
    FallbackChain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpTaskEntry {
    pub id: String,
    pub title: String,
    pub status: String,
    pub schedule: Option<String>,
    pub last_output: Option<String>,
    pub requires_approval: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerEntry {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    pub is_connected: bool,
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentLineageEntry {
    pub session_id: String,
    pub parent_session_id: Option<String>,
    pub title: String,
    pub model: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronHistoryEntry {
    pub job_id: String,
    pub job_name: String,
    pub status: String,
    pub summary: String,
    pub ran_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledWorkflowItem {
    pub id: String,
    pub name: String,
    pub mode_label: String,
    pub is_zero_token: bool,
    pub schedule_label: String,
    pub next_run_label: Option<String>,
    pub status_label: String,
    pub enabled: bool,
    pub is_local_workflow: bool,
    pub deliver_to_chat: bool,
    pub target_chat_id: Option<i64>,
    pub last_run_status: Option<String>,
    pub last_run_duration_ms: Option<u64>,
    pub last_run_tokens: Option<u64>,
    pub last_run_summary: Option<String>,
    pub pending_checkpoint_run_id: Option<String>,
    pub pending_checkpoint_reason: Option<String>,
    pub source_plugin_app_id: Option<String>,
    pub has_plugin_ui: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProactiveCommitmentItem {
    pub id: String,
    pub bot_id: String,
    pub title: String,
    pub goal: String,
    pub kind_label: String,
    pub status: String,
    pub probe_kind: String,
    pub probe_target: String,
    pub next_check_label: String,
    pub last_summary: Option<String>,
    pub check_count: u32,
    pub max_checks: u32,
    pub priority: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TasksWorkspaceAction {
    RefreshAll,
    CreateTask(String),
    ApproveTask(String),
    CallMcpTool(String, String),
    ApprovePermission(String, ToolApprovalDecision),
    CreateKanbanBoard(String),
    CreateKanbanCard {
        board_id: String,
        title: String,
        column: String,
        priority: String,
    },
    MoveKanbanCard {
        card_id: String,
        column: String,
    },
    DeleteKanbanCard(String),
    DecideHermesApproval {
        approval_id: String,
        decision: String,
    },
    SaveSkill {
        name: String,
        content: String,
        enabled: bool,
    },
    ToggleSkillEnabled {
        name: String,
        enabled: bool,
    },
    ApproveSkill(String),
    DeleteSkill(String),
    LearnSkillFromSession(String),
    ToggleNoBundledSkills(bool),
    SaveMemoryRaw {
        scope: String,
        content: String,
    },
    ReloadFrozenSnapshot,
    SaveSoul(HermesSoulDto),
    QueryHoncho(String),
    ToggleHoncho(bool),
    ToggleToolset {
        name: String,
        enabled: bool,
    },
    ApplyToolsetPreset(String),
    SetTerminalBackend(String),
    PollTerminalProcesses,
    KillTerminalProcess(String),
    SaveCronJob(HermesSaveCronRequest),
    CreateLocalScheduledWorkflow {
        name: String,
        mode: String,
        schedule: String,
        timezone: String,
        content: String,
        target_chat_id: Option<i64>,
        deliver_to_chat: bool,
    },
    ToggleCronJob {
        job_id: String,
        enabled: bool,
    },
    RunCronNow(String),
    DeleteCronJob(String),
    DryRunWorkflowOrCron {
        id: String,
        is_local_workflow: bool,
    },
    RunWorkflowOrCron {
        id: String,
        is_local_workflow: bool,
    },
    ToggleWorkflowOrCron {
        id: String,
        enabled: bool,
        is_local_workflow: bool,
    },
    DeleteWorkflowOrCron {
        id: String,
        is_local_workflow: bool,
    },
    ResumeWorkflowCheckpoint {
        run_id: String,
        workflow_id: String,
    },
    CheckProactiveCommitmentNow(String),
    SnoozeProactiveCommitment {
        id: String,
        duration_secs: u64,
    },
    CancelProactiveCommitment(String),
    OpenAutomationsStudio {
        workflow_id: Option<String>,
    },
    OpenPluginApp(String),
    SaveHeartbeat(HermesHeartbeatConfigDto),
    SearchSessions(String),
    BranchSession(String),
    CompressSession(String),
    ExportSession {
        session_id: String,
        format: String,
    },
    RollbackSession(String),
    SetApiMode(String),
    SaveProviderConfig(HermesSaveProviderRequest),
    OpenAiProvidersSettings,
    ScanMagpieSubscriptions,
    ProbeMagpieProvider(String),
}

pub fn default_28_hermes_toolsets() -> Vec<HermesToolsetDto> {
    let defs: &[(&str, &str, &str, bool)] = &[
        ("core", "Core chat & status tools", "safe", true),
        ("web", "Web search & page extraction", "safe", true),
        ("terminal", "Shell & background process execution", "high", true),
        ("file", "Workspace file read/write/patch/search", "caution", true),
        ("memory", "Bounded MEMORY.md / USER.md store", "safe", true),
        ("skills", "SKILL.md registry & /learn extraction", "caution", true),
        ("vision", "Image understanding & OCR analysis", "safe", true),
        ("image_gen", "Text-to-image synthesis", "safe", false),
        ("video_gen", "Video synthesis & clipping", "safe", false),
        ("browser", "CDP browser navigation & snapshots", "caution", false),
        ("audio_tts", "Text-to-speech WAV synthesis", "safe", true),
        ("audio_stt", "Speech-to-text transcription", "safe", true),
        ("cronjob", "Cron routines & scheduled prompts", "caution", true),
        ("subagents", "Delegated child subagents & lineage", "caution", true),
        ("code_execution", "Sandboxed expression & script runner", "high", true),
        ("clarify", "Interactive inline clarify prompts", "safe", true),
        ("todo", "Session checklist tracking", "safe", true),
        ("planning", "Structured plan specification builder", "safe", true),
        ("reasoning", "Extended reasoning scratchpad", "safe", true),
        ("mcp", "External MCP server bridge", "caution", true),
        ("kanban", "14-tool Kanban boards, cards & checklists", "safe", true),
        ("desktop_ui", "Desktop stage inspection & actions", "caution", true),
        ("computer_use", "Remote Computer CUA lease actions", "high", false),
        ("connections", "Provider & external connection manager", "caution", true),
        ("honcho", "Dialectic user modeling & memory", "safe", true),
        ("session_search", "FTS5 + CJK session search", "safe", true),
        ("workspace", "Workspace context & rollback checkpoints", "caution", true),
        ("voice", "Full-duplex Talk Mode & barge-in", "safe", true),
    ];
    defs.iter()
        .map(|(name, desc, risk, enabled)| HermesToolsetDto {
            name: (*name).to_string(),
            description: (*desc).to_string(),
            enabled: *enabled,
            tools: Vec::new(),
            risk_level: (*risk).to_string(),
        })
        .collect()
}

pub struct GlobalTasksWorkspace {
    pub active_tab: usize,
    pub tab: TasksWorkspaceTab,
    pub tasks: Vec<AcpTaskEntry>,
    pub mcp_servers: Vec<McpServerEntry>,
    pub pending_approvals: Vec<PendingToolApproval>,
    pub task_draft: String,
    pub is_loading: bool,
    pub error_message: Option<String>,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub pending_action: Option<TasksWorkspaceAction>,
    pub focus_handle: Option<FocusHandle>,
    pub active_input: StudioInputTarget,
    pub status_summary: HermesStatusDto,
    pub kanban_boards: Vec<HermesKanbanBoardDto>,
    pub active_board_id: String,
    pub kanban_board_draft: String,
    pub kanban_card_draft: String,
    pub kanban_card_column: String,
    pub hermes_approvals: Vec<HermesApprovalDto>,
    pub subagent_lineage: Vec<SubagentLineageEntry>,
    pub skills: Vec<HermesSkillDto>,
    pub skill_search_query: String,
    pub selected_skill_name: Option<String>,
    pub skill_editor_name: String,
    pub skill_editor_content: String,
    pub skill_learn_draft: String,
    pub no_bundled_skills: bool,
    pub memory_state: HermesMemoryStateDto,
    pub memory_edit_draft: String,
    pub user_edit_draft: String,
    pub snapshot_frozen_label: String,
    pub soul_state: HermesSoulDto,
    pub soul_persona_draft: String,
    pub soul_content_draft: String,
    pub honcho_state: HermesHonchoStateDto,
    pub honcho_query_draft: String,
    pub toolsets: Vec<HermesToolsetDto>,
    pub active_toolset_preset: String,
    pub terminal_backend: String,
    pub terminal_processes: Vec<HermesTerminalProcessDto>,
    pub cron_jobs: Vec<HermesCronJobDto>,
    pub scheduled_workflows: Vec<ScheduledWorkflowItem>,
    pub proactive_commitments: Vec<ProactiveCommitmentItem>,
    pub proactive_budget_summary: Option<String>,
    pub cron_history: Vec<CronHistoryEntry>,
    pub cron_name_draft: String,
    pub cron_mode_draft: String,
    pub cron_schedule_draft: String,
    pub cron_timezone_draft: String,
    pub cron_prompt_draft: String,
    pub cron_chat_draft: String,
    pub cron_deliver_to_chat: bool,
    pub heartbeat: HermesHeartbeatConfigDto,
    pub sessions: Vec<HermesSessionDto>,
    pub session_search_draft: String,
    pub session_search_hits: Vec<serde_json::Value>,
    pub selected_session_id: Option<String>,
    pub session_export_preview: Option<HermesSessionExportResponse>,
    pub providers: Vec<HermesProviderConfigDto>,
    pub magpie_state: Option<MagpieStateDto>,
    pub active_api_mode: String,
    pub fallback_chain_draft: String,
    pub usage_summary: HermesUsageSummaryDto,
}

impl GlobalTasksWorkspace {
    pub fn new() -> Self {
        Self {
            active_tab: 0,
            tab: TasksWorkspaceTab::Tasks,
            tasks: Vec::new(),
            mcp_servers: Vec::new(),
            pending_approvals: Vec::new(),
            task_draft: String::new(),
            is_loading: false,
            error_message: None,
            palette: TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12),
            language_id: "en".to_string(),
            pending_action: None,
            focus_handle: None,
            active_input: StudioInputTarget::None,
            status_summary: HermesStatusDto {
                healthy: true,
                engine: "fabushi-agent".to_string(),
                active_model: "hermes-local-v1".to_string(),
                active_provider: "local_hermes".to_string(),
                api_mode: "local_hermes".to_string(),
                toolsets_count: 28,
                tools_count: 58,
                ..Default::default()
            },
            kanban_boards: Vec::new(),
            active_board_id: String::new(),
            kanban_board_draft: String::new(),
            kanban_card_draft: String::new(),
            kanban_card_column: "Backlog".to_string(),
            hermes_approvals: Vec::new(),
            subagent_lineage: Vec::new(),
            skills: Vec::new(),
            skill_search_query: String::new(),
            selected_skill_name: None,
            skill_editor_name: String::new(),
            skill_editor_content: String::new(),
            skill_learn_draft: String::new(),
            no_bundled_skills: false,
            memory_state: HermesMemoryStateDto {
                char_limit: 2200,
                ..Default::default()
            },
            memory_edit_draft: String::new(),
            user_edit_draft: String::new(),
            snapshot_frozen_label: "Session Snapshot Frozen (Synced)".to_string(),
            soul_state: HermesSoulDto::default(),
            soul_persona_draft: "Fabushi".to_string(),
            soul_content_draft: String::new(),
            honcho_state: HermesHonchoStateDto::default(),
            honcho_query_draft: String::new(),
            toolsets: default_28_hermes_toolsets(),
            active_toolset_preset: "hermes-telegram".to_string(),
            terminal_backend: "local".to_string(),
            terminal_processes: Vec::new(),
            cron_jobs: Vec::new(),
            scheduled_workflows: Vec::new(),
            proactive_commitments: Vec::new(),
            proactive_budget_summary: None,
            cron_history: Vec::new(),
            cron_name_draft: String::new(),
            cron_mode_draft: "ai_prompt".to_string(),
            cron_schedule_draft: "0 9 * * *".to_string(),
            cron_timezone_draft: "Asia/Shanghai".to_string(),
            cron_prompt_draft: String::new(),
            cron_chat_draft: String::new(),
            cron_deliver_to_chat: true,
            heartbeat: HermesHeartbeatConfigDto {
                enabled: false,
                interval_secs: 300,
                prompt: "Check workspace & pending tasks".to_string(),
                ..Default::default()
            },
            sessions: Vec::new(),
            session_search_draft: String::new(),
            session_search_hits: Vec::new(),
            selected_session_id: None,
            session_export_preview: None,
            providers: Vec::new(),
            magpie_state: None,
            active_api_mode: "local_hermes".to_string(),
            fallback_chain_draft: "local_hermes -> openai -> anthropic".to_string(),
            usage_summary: HermesUsageSummaryDto::default(),
        }
    }

    pub fn new_live(palette: TdesktopThemePalette, language_id: &str) -> Self {
        let mut s = Self::new();
        s.palette = palette;
        s.language_id = language_id.to_string();
        s.status_summary = HermesStatusDto::default();
        s.toolsets.clear();
        s.snapshot_frozen_label.clear();
        s.soul_persona_draft.clear();
        s.active_api_mode.clear();
        s.fallback_chain_draft.clear();
        s
    }

    /// Clears all user-scoped Hermes Studio & Magpie state on logout or account switch.
    pub fn reset_on_logout(&mut self) {
        let palette = self.palette;
        let lang = self.language_id.clone();
        let focus_handle = self.focus_handle.clone();
        *self = Self::new_live(palette, &lang);
        self.focus_handle = focus_handle;
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    pub fn set_language(&mut self, language_id: impl Into<String>) {
        self.language_id = language_id.into();
    }

    pub fn sync_tasks(&mut self, tasks: Vec<AcpTaskEntry>) {
        self.tasks = tasks;
        self.is_loading = false;
    }

    pub fn sync_proactive_commitments(
        &mut self,
        items: Vec<ProactiveCommitmentItem>,
        budget_summary: Option<String>,
    ) {
        self.proactive_commitments = items;
        self.proactive_budget_summary = budget_summary;
    }

    pub fn sync_mcp_servers(&mut self, servers: Vec<McpServerEntry>) {
        self.mcp_servers = servers;
        self.is_loading = false;
    }

    pub fn sync_approvals(&mut self, requests: Vec<PendingToolApproval>) {
        self.pending_approvals = requests;
    }

    pub fn set_loading(&mut self, loading: bool, err: Option<String>) {
        self.is_loading = loading;
        self.error_message = err;
    }

    pub fn take_action(&mut self) -> Option<TasksWorkspaceAction> {
        self.pending_action.take()
    }

    pub fn set_tab(&mut self, tab: TasksWorkspaceTab) {
        if self.tab != tab {
            self.active_input = StudioInputTarget::None;
        }
        self.tab = tab;
        self.active_tab = match tab {
            TasksWorkspaceTab::Tasks | TasksWorkspaceTab::Approvals => 0,
            TasksWorkspaceTab::Skills => 1,
            TasksWorkspaceTab::MemorySoul => 2,
            TasksWorkspaceTab::McpTools => 3,
            TasksWorkspaceTab::Cron => 4,
            TasksWorkspaceTab::Sessions => 5,
        };
    }

    pub fn sync_studio_status(&mut self, status: HermesStatusDto) {
        if !status.api_mode.trim().is_empty() {
            self.active_api_mode = status.api_mode.clone();
        }
        self.status_summary = status;
        self.is_loading = false;
    }

    pub fn sync_kanban_boards(&mut self, boards: Vec<HermesKanbanBoardDto>) {
        if self.active_board_id.is_empty()
            || !boards.iter().any(|b| b.board_id == self.active_board_id)
        {
            self.active_board_id = boards
                .first()
                .map(|b| b.board_id.clone())
                .unwrap_or_default();
        }
        self.kanban_boards = boards;
    }

    pub fn sync_hermes_approvals(&mut self, approvals: Vec<HermesApprovalDto>) {
        self.hermes_approvals = approvals;
    }

    pub fn sync_skills(&mut self, skills: Vec<HermesSkillDto>) {
        if self.selected_skill_name.is_none() {
            if let Some(first) = skills.first() {
                self.selected_skill_name = Some(first.name.clone());
                self.skill_editor_name = first.name.clone();
                self.skill_editor_content = first.content.clone();
            }
        } else if let Some(ref sel) = self.selected_skill_name {
            if let Some(found) = skills.iter().find(|s| &s.name == sel) {
                self.skill_editor_name = found.name.clone();
                if self.skill_editor_content.is_empty() {
                    self.skill_editor_content = found.content.clone();
                }
            }
        }
        self.skills = skills;
    }

    pub fn sync_memory_state(&mut self, mem: HermesMemoryStateDto) {
        self.memory_edit_draft = mem.memory_markdown.clone();
        self.user_edit_draft = mem.user_markdown.clone();
        self.memory_state = mem;
        self.snapshot_frozen_label = "Snapshot Synced".to_string();
    }

    pub fn sync_soul_state(&mut self, soul: HermesSoulDto) {
        if !soul.persona_name.trim().is_empty() {
            self.soul_persona_draft = soul.persona_name.clone();
        }
        self.soul_content_draft = soul.content.clone();
        self.soul_state = soul;
    }

    pub fn sync_honcho_state(&mut self, honcho: HermesHonchoStateDto) {
        self.honcho_state = honcho;
    }

    pub fn sync_toolsets(&mut self, toolsets: Vec<HermesToolsetDto>) {
        if !toolsets.is_empty() {
            self.toolsets = toolsets;
        }
    }

    pub fn sync_terminal_processes(&mut self, procs: Vec<HermesTerminalProcessDto>) {
        self.terminal_processes = procs;
    }

    pub fn sync_cron_jobs(&mut self, jobs: Vec<HermesCronJobDto>) {
        self.cron_jobs = jobs;
    }

    pub fn sync_scheduled_workflows(&mut self, items: Vec<ScheduledWorkflowItem>) {
        self.scheduled_workflows = items;
    }

    pub fn sync_cron_history(&mut self, history: Vec<CronHistoryEntry>) {
        self.cron_history = history;
    }

    pub fn sync_heartbeat(&mut self, hb: HermesHeartbeatConfigDto) {
        self.heartbeat = hb;
    }

    pub fn sync_sessions(&mut self, sessions: Vec<HermesSessionDto>) {
        self.subagent_lineage = sessions
            .iter()
            .map(|s| SubagentLineageEntry {
                session_id: s.session_id.clone(),
                parent_session_id: s.parent_session_id.clone(),
                title: s
                    .title
                    .clone()
                    .unwrap_or_else(|| s.session_id.clone()),
                model: s.model.clone(),
                status: if s.parent_session_id.is_some() {
                    "subagent/branch".to_string()
                } else {
                    "root".to_string()
                },
            })
            .collect();
        if self.selected_session_id.is_none() {
            self.selected_session_id = sessions.first().map(|s| s.session_id.clone());
        }
        self.sessions = sessions;
    }

    pub fn sync_session_search_hits(&mut self, hits: Vec<serde_json::Value>) {
        self.session_search_hits = hits;
    }

    pub fn sync_session_export(&mut self, preview: HermesSessionExportResponse) {
        self.session_export_preview = Some(preview);
    }

    pub fn sync_providers(&mut self, providers: Vec<HermesProviderConfigDto>) {
        if let Some(active) = providers.iter().find(|p| p.is_active) {
            if !active.api_mode.trim().is_empty() {
                self.active_api_mode = active.api_mode.clone();
            }
        }
        self.providers = providers;
    }

    pub fn sync_magpie_state(&mut self, state: MagpieStateDto) {
        self.status_summary.active_provider = state.active_provider.clone();
        self.status_summary.active_model = state.active_model.clone();
        self.status_summary.allow_local_fallback = state.allow_local_fallback;
        self.status_summary.has_active_subscription = state.has_active_subscription;
        self.status_summary.has_configured_provider = state.has_configured_provider;
        self.status_summary.needs_provider_selection = state.needs_provider_selection;
        if let Some(active) = state.providers.iter().find(|p| p.is_active && p.is_selectable()) {
            if !active.api_mode.trim().is_empty() {
                self.active_api_mode = active.api_mode.clone();
                self.status_summary.api_mode = active.api_mode.clone();
            }
        }
        self.magpie_state = Some(state);
    }

    pub fn sync_usage_summary(&mut self, usage: HermesUsageSummaryDto) {
        self.usage_summary = usage;
    }

    pub fn record_cron_history(&mut self, entry: CronHistoryEntry) {
        self.cron_history.insert(0, entry);
        if self.cron_history.len() > 25 {
            self.cron_history.truncate(25);
        }
    }

    pub fn select_skill(&mut self, name: &str) {
        if let Some(sk) = self.skills.iter().find(|s| s.name == name) {
            self.selected_skill_name = Some(sk.name.clone());
            self.skill_editor_name = sk.name.clone();
            self.skill_editor_content = sk.content.clone();
        }
    }

    pub fn apply_text_key_to_active_input(&mut self, key: &str, key_char: Option<&str>) -> bool {
        let is_multiline = matches!(
            self.active_input,
            StudioInputTarget::SkillEditorContent
                | StudioInputTarget::MemoryMarkdown
                | StudioInputTarget::UserMarkdown
                | StudioInputTarget::SoulContent
                | StudioInputTarget::CronPrompt
        );
        if key == "enter" && !is_multiline {
            match self.active_input {
                StudioInputTarget::NewTask => {
                    if !self.task_draft.trim().is_empty() {
                        self.pending_action =
                            Some(TasksWorkspaceAction::CreateTask(self.task_draft.trim().to_string()));
                        self.task_draft.clear();
                        return true;
                    }
                }
                StudioInputTarget::KanbanBoardName => {
                    if !self.kanban_board_draft.trim().is_empty() {
                        self.pending_action = Some(TasksWorkspaceAction::CreateKanbanBoard(
                            self.kanban_board_draft.trim().to_string(),
                        ));
                        self.kanban_board_draft.clear();
                        return true;
                    }
                }
                StudioInputTarget::KanbanCardTitle => {
                    if !self.kanban_card_draft.trim().is_empty() {
                        self.pending_action = Some(TasksWorkspaceAction::CreateKanbanCard {
                            board_id: self.active_board_id.clone(),
                            title: self.kanban_card_draft.trim().to_string(),
                            column: self.kanban_card_column.clone(),
                            priority: "medium".to_string(),
                        });
                        self.kanban_card_draft.clear();
                        return true;
                    }
                }
                StudioInputTarget::SkillLearnName => {
                    if !self.skill_learn_draft.trim().is_empty() {
                        self.pending_action = Some(TasksWorkspaceAction::LearnSkillFromSession(
                            self.skill_learn_draft.trim().to_string(),
                        ));
                        self.skill_learn_draft.clear();
                        return true;
                    }
                }
                StudioInputTarget::HonchoQuery => {
                    if !self.honcho_query_draft.trim().is_empty() {
                        self.pending_action = Some(TasksWorkspaceAction::QueryHoncho(
                            self.honcho_query_draft.trim().to_string(),
                        ));
                        return true;
                    }
                }
                StudioInputTarget::SessionSearch => {
                    self.pending_action = Some(TasksWorkspaceAction::SearchSessions(
                        self.session_search_draft.trim().to_string(),
                    ));
                    return true;
                }
                _ => return false,
            }
            return false;
        }

        let buf = match self.active_input {
            StudioInputTarget::None => return false,
            StudioInputTarget::NewTask => &mut self.task_draft,
            StudioInputTarget::KanbanBoardName => &mut self.kanban_board_draft,
            StudioInputTarget::KanbanCardTitle => &mut self.kanban_card_draft,
            StudioInputTarget::SkillSearch => &mut self.skill_search_query,
            StudioInputTarget::SkillEditorName => &mut self.skill_editor_name,
            StudioInputTarget::SkillEditorContent => &mut self.skill_editor_content,
            StudioInputTarget::SkillLearnName => &mut self.skill_learn_draft,
            StudioInputTarget::MemoryMarkdown => &mut self.memory_edit_draft,
            StudioInputTarget::UserMarkdown => &mut self.user_edit_draft,
            StudioInputTarget::SoulPersonaName => &mut self.soul_persona_draft,
            StudioInputTarget::SoulContent => &mut self.soul_content_draft,
            StudioInputTarget::HonchoQuery => &mut self.honcho_query_draft,
            StudioInputTarget::CronName => &mut self.cron_name_draft,
            StudioInputTarget::CronSchedule => &mut self.cron_schedule_draft,
            StudioInputTarget::CronTimezone => &mut self.cron_timezone_draft,
            StudioInputTarget::CronPrompt => &mut self.cron_prompt_draft,
            StudioInputTarget::CronTargetChat => &mut self.cron_chat_draft,
            StudioInputTarget::SessionSearch => &mut self.session_search_draft,
            StudioInputTarget::FallbackChain => &mut self.fallback_chain_draft,
        };

        if key == "backspace" {
            buf.pop();
            return true;
        }
        if key == "enter" && is_multiline {
            buf.push('\n');
            return true;
        }
        if key == "space" {
            buf.push(' ');
            return true;
        }
        if let Some(ch) = key_char {
            if !ch.is_empty() && !ch.chars().any(|c| c.is_control()) {
                buf.push_str(ch);
                return true;
            }
        }
        if key.chars().count() == 1 {
            buf.push_str(key);
            return true;
        }
        false
    }

    pub fn handle_key_input(&mut self, key: &str) {
        self.apply_text_key_to_active_input(key, None);
    }

    pub fn is_active_input_multiline(&self) -> bool {
        matches!(
            self.active_input,
            StudioInputTarget::SkillEditorContent
                | StudioInputTarget::MemoryMarkdown
                | StudioInputTarget::UserMarkdown
                | StudioInputTarget::SoulContent
                | StudioInputTarget::CronPrompt
        )
    }

    pub fn active_input_text(&self) -> String {
        match self.active_input {
            StudioInputTarget::None => String::new(),
            StudioInputTarget::NewTask => self.task_draft.clone(),
            StudioInputTarget::KanbanBoardName => self.kanban_board_draft.clone(),
            StudioInputTarget::KanbanCardTitle => self.kanban_card_draft.clone(),
            StudioInputTarget::SkillSearch => self.skill_search_query.clone(),
            StudioInputTarget::SkillEditorName => self.skill_editor_name.clone(),
            StudioInputTarget::SkillEditorContent => self.skill_editor_content.clone(),
            StudioInputTarget::SkillLearnName => self.skill_learn_draft.clone(),
            StudioInputTarget::MemoryMarkdown => self.memory_edit_draft.clone(),
            StudioInputTarget::UserMarkdown => self.user_edit_draft.clone(),
            StudioInputTarget::SoulPersonaName => self.soul_persona_draft.clone(),
            StudioInputTarget::SoulContent => self.soul_content_draft.clone(),
            StudioInputTarget::HonchoQuery => self.honcho_query_draft.clone(),
            StudioInputTarget::CronName => self.cron_name_draft.clone(),
            StudioInputTarget::CronSchedule => self.cron_schedule_draft.clone(),
            StudioInputTarget::CronTimezone => self.cron_timezone_draft.clone(),
            StudioInputTarget::CronPrompt => self.cron_prompt_draft.clone(),
            StudioInputTarget::CronTargetChat => self.cron_chat_draft.clone(),
            StudioInputTarget::SessionSearch => self.session_search_draft.clone(),
            StudioInputTarget::FallbackChain => self.fallback_chain_draft.clone(),
        }
    }

    pub fn set_active_input_text(&mut self, next: String) -> bool {
        let buf = match self.active_input {
            StudioInputTarget::None => return false,
            StudioInputTarget::NewTask => &mut self.task_draft,
            StudioInputTarget::KanbanBoardName => &mut self.kanban_board_draft,
            StudioInputTarget::KanbanCardTitle => &mut self.kanban_card_draft,
            StudioInputTarget::SkillSearch => &mut self.skill_search_query,
            StudioInputTarget::SkillEditorName => &mut self.skill_editor_name,
            StudioInputTarget::SkillEditorContent => &mut self.skill_editor_content,
            StudioInputTarget::SkillLearnName => &mut self.skill_learn_draft,
            StudioInputTarget::MemoryMarkdown => &mut self.memory_edit_draft,
            StudioInputTarget::UserMarkdown => &mut self.user_edit_draft,
            StudioInputTarget::SoulPersonaName => &mut self.soul_persona_draft,
            StudioInputTarget::SoulContent => &mut self.soul_content_draft,
            StudioInputTarget::HonchoQuery => &mut self.honcho_query_draft,
            StudioInputTarget::CronName => &mut self.cron_name_draft,
            StudioInputTarget::CronSchedule => &mut self.cron_schedule_draft,
            StudioInputTarget::CronTimezone => &mut self.cron_timezone_draft,
            StudioInputTarget::CronPrompt => &mut self.cron_prompt_draft,
            StudioInputTarget::CronTargetChat => &mut self.cron_chat_draft,
            StudioInputTarget::SessionSearch => &mut self.session_search_draft,
            StudioInputTarget::FallbackChain => &mut self.fallback_chain_draft,
        };
        *buf = next;
        true
    }
}

impl Default for GlobalTasksWorkspace {
    fn default() -> Self {
        Self::new()
    }
}

pub fn localize_task_status<'a>(lang_id: &str, status: &'a str) -> &'a str {
    match status.trim().to_ascii_lowercase().as_str() {
        "pending" => tr_str(lang_id, "等待中", "pending"),
        "running" => tr_str(lang_id, "运行中", "running"),
        "completed" => tr_str(lang_id, "已完成", "completed"),
        "failed" => tr_str(lang_id, "失败", "failed"),
        _ => status,
    }
}

impl Render for GlobalTasksWorkspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_handle.is_none() {
            self.focus_handle = Some(cx.focus_handle());
        }
        let focus = self.focus_handle.clone().unwrap();
        let pal = self.palette;
        let lang = self.language_id.clone();

        let approvals_badge = self.pending_approvals.len()
            + self
                .hermes_approvals
                .iter()
                .filter(|a| a.status == "pending")
                .count();

        let tabs: &[(TasksWorkspaceTab, &str)] = &[
            (
                TasksWorkspaceTab::Tasks,
                tr_str(&lang, "任务与看板", "Tasks & Kanban"),
            ),
            (
                TasksWorkspaceTab::Skills,
                tr_str(&lang, "技能中心", "Skills Hub"),
            ),
            (
                TasksWorkspaceTab::MemorySoul,
                tr_str(&lang, "记忆与人设", "Memory & SOUL"),
            ),
            (
                TasksWorkspaceTab::McpTools,
                tr_str(&lang, "工具集与终端", "Toolsets & Terminal"),
            ),
            (
                TasksWorkspaceTab::Cron,
                tr_str(&lang, "定时与心跳", "Cron & Heartbeat"),
            ),
            (
                TasksWorkspaceTab::Sessions,
                tr_str(&lang, "会话与模型", "Sessions & Providers"),
            ),
        ];

        let summary_row = |title: String, detail: String| -> AnyElement {
            div()
                .w_full()
                .px(px(14.0))
                .py(px(10.0))
                .rounded(px(10.0))
                .bg(rgb(pal.card_bg))
                .border_1()
                .border_color(rgb(pal.border_fg))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(pal.text_secondary))
                        .child(detail),
                )
                .into_any_element()
        };

        let content: AnyElement = match self.tab {
            TasksWorkspaceTab::Tasks | TasksWorkspaceTab::Approvals => {
                let mut rows: Vec<AnyElement> = self
                    .tasks
                    .iter()
                    .take(24)
                    .map(|t| {
                        summary_row(
                            t.title.clone(),
                            format!(
                                "{} · {}",
                                t.status,
                                t.last_output.as_deref().unwrap_or("")
                            ),
                        )
                    })
                    .collect();
                for appr in self.hermes_approvals.iter().take(12) {
                    let detail = if !appr.command_preview.is_empty() {
                        appr.command_preview.clone()
                    } else {
                        appr.reason.clone()
                    };
                    rows.push(summary_row(format!("Approval: {}", appr.tool_name), detail));
                }
                if rows.is_empty() {
                    rows.push(summary_row(
                        tr_str(&lang, "任务与审批队列", "Tasks & Approvals").to_string(),
                        tr_str(&lang, "当前暂无待处理任务或审批。", "No pending tasks or approvals.").to_string(),
                    ));
                }
                div().flex().flex_col().gap(px(8.0)).children(rows).into_any_element()
            }
            TasksWorkspaceTab::Skills => {
                let rows: Vec<AnyElement> = if self.skills.is_empty() {
                    vec![summary_row(
                        tr_str(&lang, "技能中心", "Skills Hub").to_string(),
                        tr_str(&lang, "已接入统一 Fabushi Harness 技能目录。", "Connected to unified Fabushi Harness skills catalog.").to_string(),
                    )]
                } else {
                    self.skills
                        .iter()
                        .take(32)
                        .map(|s| summary_row(s.name.clone(), s.description.clone()))
                        .collect()
                };
                div().flex().flex_col().gap(px(8.0)).children(rows).into_any_element()
            }
            TasksWorkspaceTab::MemorySoul => summary_row(
                tr_str(&lang, "记忆与人设", "Memory & Persona").to_string(),
                format!(
                    "Memory: {}/{} chars · Persona: {}",
                    self.memory_state.total_chars,
                    self.memory_state.char_limit,
                    self.soul_state.persona_name
                ),
            ),
            TasksWorkspaceTab::McpTools => {
                let rows: Vec<AnyElement> = self
                    .toolsets
                    .iter()
                    .take(28)
                    .map(|ts| {
                        summary_row(
                            format!("{} ({})", ts.name, if ts.enabled { "on" } else { "off" }),
                            ts.description.clone(),
                        )
                    })
                    .collect();
                div().flex().flex_col().gap(px(8.0)).children(rows).into_any_element()
            }
            TasksWorkspaceTab::Cron => {
                let is_zh = lang.starts_with("zh");
                let amber: u32 = 0xD97706;
                let teal_zero_token: u32 = 0x0D9488;
                let mut combined: Vec<ScheduledWorkflowItem> = self.scheduled_workflows.clone();
                for j in &self.cron_jobs {
                    if combined.iter().any(|it| it.id == j.job_id) {
                        continue;
                    }
                    let next_label = j.next_run_ms.and_then(|ms| {
                        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
                            .map(|dt| dt.to_rfc3339())
                    });
                    combined.push(ScheduledWorkflowItem {
                        id: j.job_id.clone(),
                        name: j.name.clone(),
                        mode_label: tr_str(&lang, "AI 定时", "AI Scheduled").to_string(),
                        is_zero_token: false,
                        schedule_label: j.schedule.clone(),
                        next_run_label: next_label,
                        status_label: if j.enabled {
                            tr_str(&lang, "运行中", "Active").to_string()
                        } else {
                            tr_str(&lang, "已暂停", "Paused").to_string()
                        },
                        enabled: j.enabled,
                        is_local_workflow: false,
                        deliver_to_chat: j.chat_id.is_some(),
                        target_chat_id: j.chat_id,
                        last_run_status: j.last_status.clone(),
                        last_run_duration_ms: None,
                        last_run_tokens: None,
                        last_run_summary: j
                            .last_status
                            .clone()
                            .or_else(|| (!j.prompt.trim().is_empty()).then(|| j.prompt.clone())),
                        pending_checkpoint_run_id: None,
                        pending_checkpoint_reason: None,
                        source_plugin_app_id: None,
                        has_plugin_ui: false,
                    });
                }

                let mut rows: Vec<AnyElement> = Vec::new();
                rows.push(
                    div()
                        .w_full()
                        .px(px(14.0))
                        .py(px(10.0))
                        .rounded(px(10.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.12))
                        .border_1()
                        .border_color(rgb(pal.accent))
                        .flex()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(pal.text_primary))
                                        .child(tr_str(
                                            &lang,
                                            "已与 Fabushi 插件与本地调度实时同步",
                                            "Synced with Fabushi Plugins & Local Scheduler",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.text_secondary))
                                        .child(tr_str(
                                            &lang,
                                            "可在「插件」中统一管理自动化插件与 0-Token 脚本，并在此创建定时任务与查看运行状态。",
                                            "Manage automation plugins and 0-Token scripts in Plugins, and schedule or monitor runs here.",
                                        )),
                                ),
                        )
                        .into_any_element(),
                );

                // Interactive Create Custom Scheduled Workflow / Routine card wired to FabushiWorkflowService.
                let active_input = self.active_input;
                let render_cron_input = |target: StudioInputTarget,
                                         label: String,
                                         value: String,
                                         placeholder: String,
                                         min_h: f32,
                                         cx: &mut Context<Self>|
                 -> AnyElement {
                    let is_focused = active_input == target;
                    let display = if value.is_empty() {
                        if is_focused {
                            "|".to_string()
                        } else {
                            placeholder
                        }
                    } else if is_focused {
                        format!("{value}|")
                    } else {
                        value.clone()
                    };
                    let text_col = if value.is_empty() && !is_focused {
                        pal.text_secondary
                    } else {
                        pal.text_primary
                    };
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .flex_1()
                        .min_w(px(140.0))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_secondary))
                                .child(label),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_h(px(min_h))
                                .px(px(9.0))
                                .py(px(6.0))
                                .rounded(px(7.0))
                                .bg(rgb(pal.input_bg))
                                .border_1()
                                .border_color(rgb(if is_focused {
                                    pal.accent
                                } else {
                                    pal.border_fg
                                }))
                                .cursor_text()
                                .text_size(px(11.5))
                                .text_color(rgb(text_col))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        this.active_input = target;
                                        if let Some(ref fh) = this.focus_handle {
                                            window.focus(fh);
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(display),
                        )
                        .into_any_element()
                };

                let cur_mode = self.cron_mode_draft.clone();
                let deliver_checked = self.cron_deliver_to_chat;
                let mut mode_chips = div().flex().items_center().flex_wrap().gap(px(6.0));
                for (mode_id, zh_lbl, en_lbl) in [
                    ("ai_prompt", "AI 定时", "AI Scheduled"),
                    ("zero_token_script", "纯脚本 · 0 Token", "Pure Script · 0 Token"),
                    (
                        "computer_script",
                        "电脑/软件 · 0 Token",
                        "Computer/App · 0 Token",
                    ),
                ] {
                    let selected = cur_mode == mode_id;
                    let mid = mode_id.to_string();
                    mode_chips = mode_chips.child(
                        div()
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded(px(7.0))
                            .bg(rgb(if selected {
                                if mode_id == "ai_prompt" {
                                    pal.accent
                                } else {
                                    teal_zero_token
                                }
                            } else {
                                pal.input_bg
                            }))
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if selected {
                                pal.active_button_fg
                            } else {
                                pal.text_secondary
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.cron_mode_draft = mid.clone();
                                    cx.notify();
                                }),
                            )
                            .child(if is_zh { zh_lbl } else { en_lbl }),
                    );
                }

                let mut preset_chips = div().flex().items_center().flex_wrap().gap(px(5.0));
                for (sched_val, zh_lbl, en_lbl) in [
                    ("in:60s", "1分钟后", "In 60s"),
                    ("*/15 * * * *", "每15分钟", "Every 15m"),
                    ("0 9 * * *", "每天 09:00", "Daily 09:00"),
                    ("0 9 1 * *", "每月1日 09:00", "Monthly 1st"),
                ] {
                    let active = self.cron_schedule_draft.trim() == sched_val;
                    let val_s = sched_val.to_string();
                    preset_chips = preset_chips.child(
                        div()
                            .px(px(7.0))
                            .py(px(2.5))
                            .rounded(px(6.0))
                            .bg(if active {
                                TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.2)
                            } else {
                                rgb(pal.input_bg)
                            })
                            .cursor_pointer()
                            .text_size(px(10.5))
                            .text_color(rgb(if active {
                                pal.accent
                            } else {
                                pal.text_secondary
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.cron_schedule_draft = val_s.clone();
                                    cx.notify();
                                }),
                            )
                            .child(if is_zh { zh_lbl } else { en_lbl }),
                    );
                }

                let prompt_label = match cur_mode.as_str() {
                    "zero_token_script" => tr_str(
                        &lang,
                        "纯脚本内容 (支持 sh:/bash:/python3:/node: 前缀，0 Token)",
                        "Script code (optional sh:/bash:/python3:/node: prefix, 0 Token)",
                    ),
                    "computer_script" => tr_str(
                        &lang,
                        "目标应用名称或 ComputerStep JSON 数组 (0 Token)",
                        "Target app name or ComputerStep JSON array (0 Token)",
                    ),
                    _ => tr_str(
                        &lang,
                        "AI 定时执行指令 (如：每天汇总待办、检查邮件或生成简报)",
                        "AI prompt instruction (e.g. summarize today's agenda & alerts)",
                    ),
                };
                let prompt_placeholder = match cur_mode.as_str() {
                    "zero_token_script" => tr_str(
                        &lang,
                        "例如：python3: print('daily check ok')",
                        "e.g. python3: print('daily check ok')",
                    ),
                    "computer_script" => tr_str(
                        &lang,
                        "例如：Calculator 或 [{\"kind\":\"focus_app\",\"app_name\":\"Finder\"}]",
                        "e.g. Calculator or [{\"kind\":\"focus_app\",\"app_name\":\"Finder\"}]",
                    ),
                    _ => tr_str(
                        &lang,
                        "输入 AI 需要定时执行的任务指令…",
                        "Enter scheduled AI task prompt…",
                    ),
                };

                let create_card = div()
                    .w_full()
                    .px(px(14.0))
                    .py(px(12.0))
                    .rounded(px(10.0))
                    .bg(rgb(pal.card_bg))
                    .border_1()
                    .border_color(rgb(pal.border_fg))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(tr_str(
                                        &lang,
                                        "新建自定义定时工作流 / 任务",
                                        "Create Custom Scheduled Workflow / Routine",
                                    )),
                            )
                            .child(mode_chips),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(render_cron_input(
                                StudioInputTarget::CronName,
                                tr_str(&lang, "任务名称", "Workflow Name").to_string(),
                                self.cron_name_draft.clone(),
                                tr_str(&lang, "例如：每日早报 / 账单巡检", "e.g. Daily Digest").to_string(),
                                28.0,
                                cx,
                            ))
                            .child(render_cron_input(
                                StudioInputTarget::CronSchedule,
                                tr_str(&lang, "定时规则 (Cron / in:60s / every:15m)", "Schedule (Cron / in:60s / every:15m)")
                                    .to_string(),
                                self.cron_schedule_draft.clone(),
                                "0 9 * * *".to_string(),
                                28.0,
                                cx,
                            ))
                            .child(render_cron_input(
                                StudioInputTarget::CronTimezone,
                                tr_str(&lang, "时区 (IANA)", "Timezone (IANA)").to_string(),
                                self.cron_timezone_draft.clone(),
                                "Asia/Shanghai".to_string(),
                                28.0,
                                cx,
                            )),
                    )
                    .child(preset_chips)
                    .child(render_cron_input(
                        StudioInputTarget::CronPrompt,
                        prompt_label.to_string(),
                        self.cron_prompt_draft.clone(),
                        prompt_placeholder.to_string(),
                        44.0,
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .px(px(9.0))
                                            .py(px(4.0))
                                            .rounded(px(6.0))
                                            .bg(if deliver_checked {
                                                TdesktopThemePalette::rgba_with_alpha(
                                                    pal.success,
                                                    0.18,
                                                )
                                            } else {
                                                rgb(pal.input_bg)
                                            })
                                            .cursor_pointer()
                                            .text_size(px(11.0))
                                            .text_color(rgb(if deliver_checked {
                                                pal.success
                                            } else {
                                                pal.text_secondary
                                            }))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.cron_deliver_to_chat =
                                                        !this.cron_deliver_to_chat;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(if deliver_checked {
                                                tr_str(&lang, "✓ 结果投递到对话", "✓ Deliver to Chat")
                                            } else {
                                                tr_str(&lang, "仅后台记录", "Background Only")
                                            }),
                                    )
                                    .child(render_cron_input(
                                        StudioInputTarget::CronTargetChat,
                                        tr_str(&lang, "目标对话 ID (留空则当前对话)", "Target Chat ID (optional)")
                                            .to_string(),
                                        self.cron_chat_draft.clone(),
                                        tr_str(&lang, "自动使用当前对话", "Active chat").to_string(),
                                        26.0,
                                        cx,
                                    )),
                            )
                            .child(
                                div()
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(7.0))
                                    .bg(rgb(pal.accent))
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.active_button_fg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            let content = this.cron_prompt_draft.trim().to_string();
                                            if content.is_empty() {
                                                this.error_message = Some(
                                                    tr_str(
                                                        &this.language_id,
                                                        "请先输入任务指令、脚本或电脑操作步骤",
                                                        "Please enter a prompt, script, or computer automation steps first",
                                                    )
                                                    .to_string(),
                                                );
                                                cx.notify();
                                                return;
                                            }
                                            let name = {
                                                let trimmed = this.cron_name_draft.trim();
                                                if trimmed.is_empty() {
                                                    content.chars().take(28).collect::<String>()
                                                } else {
                                                    trimmed.to_string()
                                                }
                                            };
                                            let target_chat_id = this
                                                .cron_chat_draft
                                                .trim()
                                                .parse::<i64>()
                                                .ok()
                                                .filter(|&cid| cid > 0);
                                            this.error_message = None;
                                            this.pending_action = Some(
                                                TasksWorkspaceAction::CreateLocalScheduledWorkflow {
                                                    name,
                                                    mode: this.cron_mode_draft.clone(),
                                                    schedule: this
                                                        .cron_schedule_draft
                                                        .trim()
                                                        .to_string(),
                                                    timezone: this
                                                        .cron_timezone_draft
                                                        .trim()
                                                        .to_string(),
                                                    content,
                                                    target_chat_id,
                                                    deliver_to_chat: this.cron_deliver_to_chat,
                                                },
                                            );
                                            this.cron_name_draft.clear();
                                            this.cron_prompt_draft.clear();
                                            this.active_input = StudioInputTarget::None;
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(&lang, "创建并启用", "Create & Schedule")),
                            ),
                    );
                rows.push(create_card.into_any_element());

                // ── Proactive Agenda & Watchers (`主动日程 / 跟进计划`) ──
                let mut agenda_header = div()
                    .pt(px(4.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(tr_str(
                                        &lang,
                                        "主动日程 / 跟进计划",
                                        "Proactive Agenda & Watchers",
                                    )),
                            )
                            .child(
                                div()
                                    .px(px(7.0))
                                    .py(px(1.5))
                                    .rounded(px(999.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.accent))
                                    .child(format!("{}", self.proactive_commitments.len())),
                            ),
                    );
                if let Some(ref budget_txt) = self.proactive_budget_summary {
                    agenda_header = agenda_header.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(pal.text_secondary))
                            .child(budget_txt.clone()),
                    );
                }
                rows.push(agenda_header.into_any_element());

                if self.proactive_commitments.is_empty() {
                    rows.push(summary_row(
                        tr_str(&lang, "暂无活跃的主动跟进计划", "No Active Proactive Commitments")
                            .to_string(),
                        tr_str(
                            &lang,
                            "当你把长耗时任务、构建监控或待办跟进委托给管家时，会自动出现在这里并零成本静默盯守进度。",
                            "When you delegate long-running watches, follow-ups, or reminders to your assistant, they appear here and run silently at zero token cost.",
                        )
                        .to_string(),
                    ));
                } else {
                    for cmt in self.proactive_commitments.iter().take(24) {
                        let id_check = cmt.id.clone();
                        let id_snooze = cmt.id.clone();
                        let id_cancel = cmt.id.clone();
                        let (status_color, status_label) = match cmt.status.as_str() {
                            "watching" => (pal.accent, tr_str(&lang, "盯守中", "Watching")),
                            "scheduled" => (teal_zero_token, tr_str(&lang, "已排程", "Scheduled")),
                            "waiting_user" => (amber, tr_str(&lang, "待你处理", "Needs Action")),
                            "snoozed" => (pal.text_secondary, tr_str(&lang, "已延后", "Snoozed")),
                            "evaluating" => (0x7C3AED, tr_str(&lang, "检查中", "Checking")),
                            _ => (pal.text_secondary, cmt.status.as_str()),
                        };
                        let mut meta_bits = vec![if is_zh {
                            format!("下次检查: {}", cmt.next_check_label)
                        } else {
                            format!("Next check: {}", cmt.next_check_label)
                        }];
                        if !cmt.probe_target.trim().is_empty() {
                            meta_bits.push(format!("{}: {}", cmt.probe_kind, cmt.probe_target));
                        }
                        meta_bits.push(if is_zh {
                            format!("已检 {}/{}", cmt.check_count, cmt.max_checks)
                        } else {
                            format!("Checks {}/{}", cmt.check_count, cmt.max_checks)
                        });

                        let mut card = div()
                            .px(px(12.0))
                            .py(px(10.0))
                            .rounded(px(10.0))
                            .bg(rgb(pal.card_bg))
                            .border_1()
                            .border_color(rgb(if cmt.status == "waiting_user" {
                                amber
                            } else {
                                pal.border_fg
                            }))
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pal.text_primary))
                                            .child(cmt.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded(px(999.0))
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                status_color,
                                                0.16,
                                            ))
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(status_color))
                                            .child(status_label.to_string()),
                                    )
                                    .child(
                                        div()
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded(px(999.0))
                                            .bg(rgb(pal.input_bg))
                                            .text_size(px(10.5))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(cmt.kind_label.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(meta_bits.join(" · ")),
                            );

                        if let Some(ref last) = cmt.last_summary {
                            let clean = last.trim();
                            if !clean.is_empty() {
                                card = card.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(rgb(pal.text_primary))
                                        .child(clean.to_string()),
                                );
                            }
                        } else if !cmt.goal.trim().is_empty() {
                            card = card.child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(cmt.goal.clone()),
                            );
                        }

                        card = card.child(
                            div()
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap(px(6.0))
                                .pt(px(2.0))
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "proactive-check-now-{}",
                                            cmt.id
                                        )))
                                        .px(px(9.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.accent))
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(pal.active_button_fg))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_action = Some(
                                                    TasksWorkspaceAction::CheckProactiveCommitmentNow(
                                                        id_check.clone(),
                                                    ),
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(&lang, "立即检查", "Check Now")),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "proactive-snooze-1h-{}",
                                            cmt.id
                                        )))
                                        .px(px(9.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.input_bg))
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.text_primary))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_action = Some(
                                                    TasksWorkspaceAction::SnoozeProactiveCommitment {
                                                        id: id_snooze.clone(),
                                                        duration_secs: 3_600,
                                                    },
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(&lang, "延后 1h", "Snooze 1h")),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "proactive-cancel-{}",
                                            cmt.id
                                        )))
                                        .px(px(9.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.14))
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.danger))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_action = Some(
                                                    TasksWorkspaceAction::CancelProactiveCommitment(
                                                        id_cancel.clone(),
                                                    ),
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(&lang, "取消", "Cancel")),
                                ),
                        );
                        rows.push(card.into_any_element());
                    }
                }

                if combined.is_empty() {
                    rows.push(summary_row(
                        tr_str(&lang, "定时工作流与调度", "Scheduled Workflows & Cron")
                            .to_string(),
                        tr_str(
                            &lang,
                            "当前暂无内部定时工作流。可在上方直接创建，或在对话/「插件」中导入或蒸馏生成 0 Token 自动化插件。",
                            "No internal scheduled workflows yet. Create one above or import/distill a 0-Token automation plugin in chat or Plugins.",
                        )
                        .to_string(),
                    ));
                } else {
                    for item in combined.into_iter().take(32) {
                        let id_dry = item.id.clone();
                        let id_run = item.id.clone();
                        let id_tog = item.id.clone();
                        let id_del = item.id.clone();
                        let plugin_ui_app = item
                            .has_plugin_ui
                            .then(|| item.source_plugin_app_id.clone())
                            .flatten();
                        let is_local = item.is_local_workflow;
                        let enabled = item.enabled;
                        let has_cp = item.pending_checkpoint_run_id.is_some();
                        let mode_color = if item.source_plugin_app_id.is_some() {
                            0x7C3AED
                        } else if item.is_zero_token {
                            teal_zero_token
                        } else {
                            pal.accent
                        };
                        let status_color = if has_cp {
                            amber
                        } else if item.last_run_status.as_deref() == Some("failed") {
                            pal.danger
                        } else if item.last_run_status.as_deref() == Some("skipped") {
                            teal_zero_token
                        } else if enabled {
                            pal.success
                        } else {
                            pal.text_secondary
                        };

                        let mut meta_parts = vec![item.schedule_label.clone()];
                        if let Some(ref next_at) = item.next_run_label {
                            meta_parts.push(if is_zh {
                                format!("下次执行: {next_at}")
                            } else {
                                format!("Next: {next_at}")
                            });
                        }

                        let mut header_badges = div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(item.name.clone()),
                            )
                            .child(
                                div()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(mode_color, 0.16))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(mode_color))
                                    .child(item.mode_label.clone()),
                            )
                            .child(
                                div()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(status_color, 0.16))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(status_color))
                                    .child(item.status_label.clone()),
                            );
                        if let Some(ref plugin_id) = item.source_plugin_app_id {
                            header_badges = header_badges.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(0x7C3AED, 0.16))
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0x7C3AED))
                                    .child(format!("🧩 {plugin_id}")),
                            );
                        }
                        if item.deliver_to_chat {
                            let chat_tag = match item.target_chat_id {
                                Some(cid) => {
                                    if is_zh {
                                        format!("投递对话 #{cid}")
                                    } else {
                                        format!("Chat #{cid}")
                                    }
                                }
                                None => tr_str(&lang, "投递对话", "Chat Delivery").to_string(),
                            };
                            header_badges = header_badges.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(rgb(pal.input_bg))
                                    .text_size(px(10.0))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(chat_tag),
                            );
                        }

                        let mut card = div()
                            .w_full()
                            .px(px(14.0))
                            .py(px(11.0))
                            .rounded(px(10.0))
                            .bg(rgb(pal.card_bg))
                            .border_1()
                            .border_color(rgb(if has_cp { amber } else { pal.border_fg }))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(header_badges),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(meta_parts.join(" · ")),
                            );

                        if item.last_run_status.is_some()
                            || item.last_run_duration_ms.is_some()
                            || item.last_run_tokens.is_some()
                            || item.last_run_summary.is_some()
                        {
                            let mut telemetry_parts: Vec<String> = Vec::new();
                            if let Some(ref st) = item.last_run_status {
                                telemetry_parts.push(st.clone());
                            }
                            if let Some(tokens) = item.last_run_tokens {
                                telemetry_parts.push(if tokens == 0 {
                                    "0 Token".to_string()
                                } else {
                                    format!("{tokens} Token")
                                });
                            }
                            if let Some(dur) = item.last_run_duration_ms {
                                telemetry_parts.push(format!("{dur}ms"));
                            }
                            let mut last_line = String::new();
                            if !telemetry_parts.is_empty() {
                                last_line.push_str(&format!("[{}]", telemetry_parts.join(" · ")));
                            }
                            if let Some(ref summary) = item.last_run_summary {
                                let trimmed = summary.trim();
                                if !trimmed.is_empty() {
                                    if !last_line.is_empty() {
                                        last_line.push(' ');
                                    }
                                    last_line.push_str(trimmed);
                                }
                            }
                            if !last_line.is_empty() {
                                card = card.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(rgb(pal.text_secondary))
                                        .child(if is_zh {
                                            format!("最近执行: {last_line}")
                                        } else {
                                            format!("Last run: {last_line}")
                                        }),
                                );
                            }
                        }

                        if let Some(cp_run_id) = item.pending_checkpoint_run_id.clone() {
                            let cp_wf_id = item.id.clone();
                            let cp_reason = item.pending_checkpoint_reason.clone().unwrap_or_else(
                                || {
                                    tr_str(
                                        &lang,
                                        "需要完成人工登录/验证码或审批后继续",
                                        "Human login/CAPTCHA or approval required to continue",
                                    )
                                    .to_string()
                                },
                            );
                            card = card.child(
                                div()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(amber, 0.14))
                                    .border_1()
                                    .border_color(rgb(amber))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(rgb(amber))
                                            .child(cp_reason),
                                    )
                                    .child(
                                        div()
                                            .px(px(9.0))
                                            .py(px(4.0))
                                            .rounded(px(6.0))
                                            .bg(rgb(amber))
                                            .cursor_pointer()
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pal.active_button_fg))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.pending_action = Some(
                                                        TasksWorkspaceAction::ResumeWorkflowCheckpoint {
                                                            run_id: cp_run_id.clone(),
                                                            workflow_id: cp_wf_id.clone(),
                                                        },
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(&lang, "继续执行", "Resume")),
                                    ),
                            );
                        }

                        card = card.child(
                            div()
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap(px(6.0))
                                .pt(px(2.0))
                                .child(
                                    div()
                                        .px(px(9.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.input_bg))
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(pal.text_primary))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_action = Some(
                                                    TasksWorkspaceAction::DryRunWorkflowOrCron {
                                                        id: id_dry.clone(),
                                                        is_local_workflow: is_local,
                                                    },
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(&lang, "试跑 (Dry-Run)", "Test Run (Dry)")),
                                )
                                .child(
                                    div()
                                        .px(px(9.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.accent))
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(pal.active_button_fg))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_action = Some(
                                                    TasksWorkspaceAction::RunWorkflowOrCron {
                                                        id: id_run.clone(),
                                                        is_local_workflow: is_local,
                                                    },
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(&lang, "立即运行", "Run Now")),
                                )
                                .child(
                                    div()
                                        .px(px(9.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.input_bg))
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.text_primary))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_action = Some(
                                                    TasksWorkspaceAction::ToggleWorkflowOrCron {
                                                        id: id_tog.clone(),
                                                        enabled: !enabled,
                                                        is_local_workflow: is_local,
                                                    },
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(if enabled {
                                            tr_str(&lang, "暂停", "Pause")
                                        } else {
                                            tr_str(&lang, "恢复", "Resume")
                                        }),
                                )
                                .when_some(plugin_ui_app, |el, app_id| {
                                    el.child(
                                        div()
                                            .px(px(9.0))
                                            .py(px(4.0))
                                            .rounded(px(6.0))
                                            .bg(TdesktopThemePalette::rgba_with_alpha(0x7C3AED, 0.16))
                                            .cursor_pointer()
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0x7C3AED))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.pending_action = Some(
                                                        TasksWorkspaceAction::OpenPluginApp(
                                                            app_id.clone(),
                                                        ),
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(&lang, "打开插件界面", "Open Plugin UI")),
                                    )
                                })
                                .child(
                                    div()
                                        .px(px(9.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.14))
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.danger))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_action = Some(
                                                    TasksWorkspaceAction::DeleteWorkflowOrCron {
                                                        id: id_del.clone(),
                                                        is_local_workflow: is_local,
                                                    },
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(&lang, "删除", "Delete")),
                                ),
                        );

                        rows.push(card.into_any_element());
                    }
                }

                if !self.cron_history.is_empty() {
                    rows.push(
                        div()
                            .pt(px(6.0))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_secondary))
                            .child(tr_str(&lang, "最近执行记录", "Recent Execution History"))
                            .into_any_element(),
                    );
                    for entry in self.cron_history.iter().take(20) {
                        let ts_str = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
                            entry.ran_at_ms,
                        )
                        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                        .unwrap_or_default();
                        rows.push(summary_row(
                            format!("{} · [{}] · {}", entry.job_name, entry.status, ts_str),
                            entry.summary.clone(),
                        ));
                    }
                }

                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .children(rows)
                    .into_any_element()
            }
            TasksWorkspaceTab::Sessions => summary_row(
                tr_str(&lang, "会话与模型", "Sessions & Providers").to_string(),
                format!(
                    "Model: {} · Provider: {} · Active sessions: {}",
                    self.status_summary.active_model,
                    self.status_summary.active_provider,
                    self.sessions.len()
                ),
            ),
        };

        div()
            .id("hermes-agent-studio-root")
            .track_focus(&focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if this.apply_text_key_to_active_input(
                    ev.keystroke.key.as_str(),
                    ev.keystroke.key_char.as_deref(),
                ) {
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
            .flex()
            .flex_col()
            .size_full()
            .min_h(px(0.0))
            .gap(px(12.0))
            .child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(10.0))
                    .bg(rgb(pal.card_bg))
                    .border_1()
                    .border_color(rgb(pal.border_fg))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(tabs.iter().map(|(tab_val, label)| {
                                let is_sel = self.tab == *tab_val
                                    || (*tab_val == TasksWorkspaceTab::Tasks
                                        && self.tab == TasksWorkspaceTab::Approvals);
                                let target_tab = *tab_val;
                                let display = if *tab_val == TasksWorkspaceTab::Tasks
                                    && approvals_badge > 0
                                {
                                    format!("{} ({})", label, approvals_badge)
                                } else {
                                    (*label).to_string()
                                };
                                div()
                                    .px(px(11.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(if is_sel { pal.accent } else { pal.input_bg }))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(if is_sel {
                                        pal.active_button_fg
                                    } else {
                                        pal.text_secondary
                                    }))
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.set_tab(target_tab);
                                            cx.notify();
                                        }),
                                    )
                                    .child(display)
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(
                                        if self.status_summary.healthy {
                                            pal.success
                                        } else {
                                            pal.danger
                                        },
                                        0.16,
                                    ))
                                    .text_xs()
                                    .text_color(rgb(if self.status_summary.healthy {
                                        pal.success
                                    } else {
                                        pal.danger
                                    }))
                                    .child(format!(
                                        "{} · {} ({})",
                                        self.status_summary.engine,
                                        self.status_summary.active_model,
                                        self.active_api_mode
                                    )),
                            )
                            .child(
                                div()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(rgb(pal.input_bg))
                                    .cursor_pointer()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.pending_action =
                                                Some(TasksWorkspaceAction::RefreshAll);
                                            cx.notify();
                                        }),
                                    )
                                    .child(if self.is_loading {
                                        tr_str(&lang, "同步中...", "Syncing...")
                                    } else {
                                        tr_str(&lang, "刷新", "Refresh")
                                    }),
                            ),
                    ),
            )
            .when_some(self.error_message.clone(), |el, err| {
                el.child(
                    div()
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.14))
                        .border_1()
                        .border_color(rgb(pal.danger))
                        .text_xs()
                        .text_color(rgb(pal.danger))
                        .child(err),
                )
            })
            .child(
                div()
                    .id("hermes-studio-body-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .child(content),
            )
    }
}

#[allow(dead_code)]
fn _keep_icon_helper_linked(pal: &TdesktopThemePalette) -> AnyElement {
    tg_icon(IconName::BotRobot, 14.0, pal.accent).into_any_element()
}
