//! Unified Fabushi Automations Studio state, view-models, actions, and `FabushiWorkflowService`
//! hydration/mutation engine.
//!
//! Replaces the legacy infinite node-graph canvas as the primary Desktop surface for managing:
//! - Lightweight Scheduled AI Prompts (`AiPrompt`)
//! - Standardized Zero-Token Scripts (`fabushi.automation/v1` + PEP 723 + `0/10/20` exit codes)
//! - Zero-Token Browser / Computer / WASM Automations
//! - Standard `.zip` Plugin Automations (both headless and UI-backed)

use std::collections::{BTreeMap, BTreeSet};

use fabushi_harness::scheduler::{MisfirePolicy, ScheduleSpec, validate_schedule_spec};
use fabushi_harness::workflows::{
    CreateWorkflowInput, DurableWorkflow, FabushiWorkflowService, FlowNodeKind,
    NodeExecutionTrace, QuickScriptWorkflowRequest, RunOp, SelfHealPatchProposal,
    UpdateWorkflowInput, WorkflowExecutionMode, WorkflowRecord, WorkflowRunReport,
    WorkflowRunState, WorkflowRunStatus,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::i18n::tr_str;

/// Left-pane filter categories for the unified Master-Detail Automations Studio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AutomationFilterTab {
    #[default]
    All,
    ZeroToken,
    AiTasks,
    NeedsTakeover,
}

impl AutomationFilterTab {
    pub const ALL: [Self; 4] = [
        Self::All,
        Self::ZeroToken,
        Self::AiTasks,
        Self::NeedsTakeover,
    ];

    pub fn label(self, lang: &str) -> &'static str {
        match self {
            Self::All => tr_str(lang, "全部", "All"),
            Self::ZeroToken => tr_str(lang, "0-Token 脚本/插件", "0-Token Scripts & Plugins"),
            Self::AiTasks => tr_str(lang, "AI 智能任务", "AI Tasks"),
            Self::NeedsTakeover => tr_str(lang, "待接管", "Needs Takeover"),
        }
    }
}

/// Delivery mode configured for an automation's output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AutomationDeliveryMode {
    #[default]
    DesktopNotify,
    TargetChat,
    SilentRecord,
}

impl AutomationDeliveryMode {
    pub fn label(self, lang: &str) -> &'static str {
        match self {
            Self::DesktopNotify => tr_str(lang, "桌面通知", "Desktop Notification"),
            Self::TargetChat => tr_str(lang, "指定会话", "Target Chat"),
            Self::SilentRecord => tr_str(lang, "静默记录", "Silent Log"),
        }
    }
}

/// Schedule preset shortcuts shown in the Schedule & Delivery card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutomationSchedulePreset {
    Manual,
    Hourly,
    Daily,
    Weekly,
    Monthly,
    Custom,
}

impl AutomationSchedulePreset {
    pub const ALL: [Self; 6] = [
        Self::Manual,
        Self::Hourly,
        Self::Daily,
        Self::Weekly,
        Self::Monthly,
        Self::Custom,
    ];

    pub fn label(self, lang: &str) -> &'static str {
        match self {
            Self::Manual => tr_str(lang, "仅手动", "Manual"),
            Self::Hourly => tr_str(lang, "每小时", "Hourly"),
            Self::Daily => tr_str(lang, "每天", "Daily"),
            Self::Weekly => tr_str(lang, "每周", "Weekly"),
            Self::Monthly => tr_str(lang, "每月", "Monthly"),
            Self::Custom => tr_str(lang, "自定义 Cron", "Custom Cron"),
        }
    }

    pub fn default_cron(self) -> Option<&'static str> {
        match self {
            Self::Manual => None,
            Self::Hourly => Some("0 * * * *"),
            Self::Daily => Some("0 8 * * *"),
            Self::Weekly => Some("0 9 * * 1"),
            Self::Monthly => Some("0 9 1 * *"),
            Self::Custom => Some("*/15 * * * *"),
        }
    }
}

/// Normalized visual status badge for an automation run (including standard exit code `10` Skipped
/// and exit code `20` Needs Takeover).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutomationRunBadge {
    Completed,
    Skipped,
    PausedTakeover,
    PausedApproval,
    Running,
    Failed,
    NeverRun,
}

impl AutomationRunBadge {
    pub fn from_status(status: Option<WorkflowRunStatus>) -> Self {
        match status {
            None => Self::NeverRun,
            Some(s) => match s.as_str() {
                "completed" => Self::Completed,
                "skipped" => Self::Skipped,
                "paused_for_takeover" => Self::PausedTakeover,
                "paused_for_approval" => Self::PausedApproval,
                "running" | "paused_for_sleep" | "paused_for_event" => Self::Running,
                _ => Self::Failed,
            },
        }
    }

    pub fn label(self, lang: &str) -> &'static str {
        match self {
            Self::Completed => tr_str(lang, "完成", "Completed"),
            Self::Skipped => tr_str(lang, "无变化跳过", "Skipped (No-Op)"),
            Self::PausedTakeover => tr_str(lang, "待人工接管", "Needs Takeover"),
            Self::PausedApproval => tr_str(lang, "待审批", "Needs Approval"),
            Self::Running => tr_str(lang, "运行中", "Running"),
            Self::Failed => tr_str(lang, "失败", "Failed"),
            Self::NeverRun => tr_str(lang, "未运行", "Never Run"),
        }
    }
}

use super::workflow_canvas::InstalledPluginPickerItem;

/// Linear step card displayed in the right-pane vertical pipeline for 0-Token scripts & plugins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationLinearStep {
    pub step_id: String,
    pub kind_badge: String,
    pub title: String,
    pub subtitle: String,
    pub code_preview: Option<String>,
    pub pep723_requires_python: Option<String>,
    pub pep723_dependencies: Vec<String>,
    pub vault_secret_keys: Vec<String>,
    pub bound_plugin_badges: Vec<String>,
    pub params: BTreeMap<String, String>,
    pub is_zero_token: bool,
}

/// Single run history record hydrated for the detail Run History & Live Trace Timeline.
#[derive(Debug, Clone)]
pub struct AutomationRunTimelineItem {
    pub run_id: String,
    pub badge: AutomationRunBadge,
    pub status_raw: String,
    pub dry_run: bool,
    pub trigger_source: String,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub duration_ms: Option<u64>,
    pub llm_tokens_used: u64,
    pub summary_text: String,
    pub full_output: String,
    pub pending_takeover_reason: Option<String>,
    pub pending_takeover_url: Option<String>,
    pub pending_approval_reason: Option<String>,
    pub self_heal_proposal: Option<SelfHealPatchProposal>,
    pub traces: Vec<NodeExecutionTrace>,
}

/// Master list + detail snapshot of one unified Fabushi automation.
#[derive(Debug, Clone)]
pub struct AutomationEntry {
    pub workflow_id: String,
    pub name: String,
    pub description: String,
    pub mode: WorkflowExecutionMode,
    pub is_zero_token: bool,
    pub source_plugin_app_id: Option<String>,
    pub source_plugin_automation_id: Option<String>,
    pub has_plugin_ui: bool,
    pub bound_plugin_app_ids: Vec<String>,
    pub enabled: bool,
    pub schedule: Option<ScheduleSpec>,
    pub schedule_preset: AutomationSchedulePreset,
    pub schedule_cron: String,
    pub timezone: String,
    pub wake_catch_up: bool,
    pub schedule_human: String,
    pub next_run_label: Option<String>,
    pub delivery_mode: AutomationDeliveryMode,
    pub deliver_to_chat: bool,
    pub target_chat_id: Option<i64>,
    pub ai_prompt: Option<String>,
    pub ai_model: Option<String>,
    pub script_interpreter: Option<String>,
    pub script_code: Option<String>,
    pub pep723_requires_python: Option<String>,
    pub pep723_dependencies: Vec<String>,
    pub vault_secret_keys: Vec<String>,
    pub input_params: BTreeMap<String, String>,
    pub linear_steps: Vec<AutomationLinearStep>,
    pub last_badge: AutomationRunBadge,
    pub last_duration_ms: Option<u64>,
    pub last_tokens: Option<u64>,
    pub last_summary: Option<String>,
    pub has_pending_takeover: bool,
    pub runs: Vec<AutomationRunTimelineItem>,
    pub workflow: DurableWorkflow,
}

/// Active inline text input field inside Automations Studio (for native OS IME & keyboard editing).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AutomationInputTarget {
    #[default]
    None,
    Search,
    CreateName,
    CreateCron,
    CreateTimezone,
    CreateTargetChat,
    CreateContent,
    EditName,
    EditCron,
    EditTimezone,
    EditTargetChat,
    EditPrompt,
    EditScript,
    EditParamValue(String),
}

/// Draft state for the lightweight "+ 新建自动化" inline creator.
#[derive(Debug, Clone)]
pub struct CreateAutomationDraft {
    pub open: bool,
    /// `false` = AI Intelligent Task (`AiPrompt`), `true` = 0-Token Script (`ZeroTokenScript`).
    pub is_zero_token_script: bool,
    pub interpreter: String,
    pub name: String,
    pub schedule_preset: AutomationSchedulePreset,
    pub cron_expr: String,
    pub timezone: String,
    pub wake_catch_up: bool,
    pub delivery_mode: AutomationDeliveryMode,
    pub target_chat_id: String,
    pub content: String,
}

impl Default for CreateAutomationDraft {
    fn default() -> Self {
        Self {
            open: false,
            is_zero_token_script: false,
            interpreter: "python3".to_string(),
            name: String::new(),
            schedule_preset: AutomationSchedulePreset::Daily,
            cron_expr: "0 8 * * *".to_string(),
            timezone: "Asia/Shanghai".to_string(),
            wake_catch_up: true,
            delivery_mode: AutomationDeliveryMode::DesktopNotify,
            target_chat_id: String::new(),
            content: String::new(),
        }
    }
}

/// Editable detail-pane buffers synchronized when selecting an automation.
#[derive(Debug, Clone, Default)]
pub struct AutomationDetailDraft {
    pub workflow_id: String,
    pub name: String,
    pub schedule_preset: Option<AutomationSchedulePreset>,
    pub cron_expr: String,
    pub timezone: String,
    pub wake_catch_up: bool,
    pub delivery_mode: AutomationDeliveryMode,
    pub target_chat_id: String,
    pub ai_prompt: String,
    pub ai_model: String,
    pub script_code: String,
    pub params: BTreeMap<String, String>,
    pub dirty: bool,
}

/// Interactive UI actions emitted by the unified Automations Studio renderer.
#[derive(Debug, Clone)]
pub enum AutomationStudioAction {
    Refresh,
    SetFilter(AutomationFilterTab),
    SelectAutomation(String),
    FocusInput(AutomationInputTarget),
    ClearSearch,
    // Create flow
    OpenCreateModal {
        zero_token_script: bool,
    },
    CloseCreateModal,
    SetCreateMode {
        zero_token_script: bool,
    },
    SetCreateInterpreter(String),
    SetCreateSchedulePreset(AutomationSchedulePreset),
    ToggleCreateWakeCatchUp,
    SetCreateDeliveryMode(AutomationDeliveryMode),
    ApplyCreateStarter(&'static str),
    SubmitCreate,
    // Selected item controls
    ToggleEnabled {
        workflow_id: String,
        enabled: bool,
    },
    RunNow(String),
    DryRun(String),
    DeleteAutomation(String),
    SetDetailSchedulePreset(AutomationSchedulePreset),
    ToggleDetailWakeCatchUp,
    SetDetailDeliveryMode(AutomationDeliveryMode),
    SetDetailAiModel(String),
    SaveDetailChanges,
    ToggleStepCodeExpanded(String),
    ToggleRunTraceExpanded(String),
    // Human-in-the-loop & self-heal
    ResumeTakeover {
        run_id: String,
        workflow_id: String,
        approve: bool,
    },
    ApproveSelfHealPatch {
        workflow_id: String,
        run_id: String,
    },
    DismissSelfHealPatch {
        run_id: String,
    },
    // Plugin ecosystem & dual-view Canvas bridges (dispatched to AppShell via OpenBotWorkspaceEvent)
    OpenInCanvas(String),
    ImportPluginArchive,
    OpenPluginUi(String),
    DistillToPluginZip(String),
    ExportPluginZip(String),
    DismissBanner,
}

/// Host-level side effect requested by an [`AutomationStudioAction`] that `OpenBotWorkspaceShell`
/// forwards to `AppShell` (native file dialogs, plugin UI launch, async background execution).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutomationHostEffect {
    None,
    OpenInCanvas(String),
    RunWorkflow {
        workflow_id: String,
        dry_run: bool,
        params: BTreeMap<String, String>,
    },
    ResumeTakeover {
        run_id: String,
        workflow_id: String,
        approve: bool,
    },
    ImportPluginArchive,
    OpenPluginUi(String),
    DistillToPluginZip(String),
    ExportPluginZip(String),
    ChangedAndToast(String),
}

/// Complete state of the unified Fabushi Automations Studio hosted inside `OpenBotWorkspaceShell`.
#[derive(Debug, Clone, Default)]
pub struct AutomationsStudioState {
    pub items: Vec<AutomationEntry>,
    pub selected_id: Option<String>,
    pub filter: AutomationFilterTab,
    pub search_query: String,
    pub active_input: AutomationInputTarget,
    pub create_draft: CreateAutomationDraft,
    pub detail_draft: AutomationDetailDraft,
    pub expanded_step_ids: BTreeSet<String>,
    pub expanded_run_ids: BTreeSet<String>,
    pub dismissed_heal_run_ids: BTreeSet<String>,
    pub running_workflow_id: Option<String>,
    pub dry_run_permission_preview: BTreeMap<String, String>,
    pub status_banner: Option<(String, bool)>,
    pub available_plugins: Vec<InstalledPluginPickerItem>,
    pub hydrated: bool,
}

impl AutomationsStudioState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn plugin_display_name<'a>(&'a self, app_id: &'a str) -> &'a str {
        let trimmed = app_id.trim();
        if trimmed.is_empty() {
            return "";
        }
        self.available_plugins
            .iter()
            .find(|p| p.app_id == trimmed || p.slug == trimmed)
            .map(|p| p.name.as_str())
            .unwrap_or(trimmed)
    }

    pub fn has_active_text_input(&self) -> bool {
        self.active_input != AutomationInputTarget::None
    }

    pub fn active_input_text(&self) -> &str {
        match &self.active_input {
            AutomationInputTarget::None => "",
            AutomationInputTarget::Search => &self.search_query,
            AutomationInputTarget::CreateName => &self.create_draft.name,
            AutomationInputTarget::CreateCron => &self.create_draft.cron_expr,
            AutomationInputTarget::CreateTimezone => &self.create_draft.timezone,
            AutomationInputTarget::CreateTargetChat => &self.create_draft.target_chat_id,
            AutomationInputTarget::CreateContent => &self.create_draft.content,
            AutomationInputTarget::EditName => &self.detail_draft.name,
            AutomationInputTarget::EditCron => &self.detail_draft.cron_expr,
            AutomationInputTarget::EditTimezone => &self.detail_draft.timezone,
            AutomationInputTarget::EditTargetChat => &self.detail_draft.target_chat_id,
            AutomationInputTarget::EditPrompt => &self.detail_draft.ai_prompt,
            AutomationInputTarget::EditScript => &self.detail_draft.script_code,
            AutomationInputTarget::EditParamValue(k) => self
                .detail_draft
                .params
                .get(k)
                .map(String::as_str)
                .unwrap_or(""),
        }
    }

    pub fn active_input_mut(&mut self) -> Option<&mut String> {
        match &self.active_input {
            AutomationInputTarget::None => None,
            AutomationInputTarget::Search => Some(&mut self.search_query),
            AutomationInputTarget::CreateName => Some(&mut self.create_draft.name),
            AutomationInputTarget::CreateCron => Some(&mut self.create_draft.cron_expr),
            AutomationInputTarget::CreateTimezone => Some(&mut self.create_draft.timezone),
            AutomationInputTarget::CreateTargetChat => Some(&mut self.create_draft.target_chat_id),
            AutomationInputTarget::CreateContent => Some(&mut self.create_draft.content),
            AutomationInputTarget::EditName => {
                self.detail_draft.dirty = true;
                Some(&mut self.detail_draft.name)
            }
            AutomationInputTarget::EditCron => {
                self.detail_draft.schedule_preset = Some(AutomationSchedulePreset::Custom);
                self.detail_draft.dirty = true;
                Some(&mut self.detail_draft.cron_expr)
            }
            AutomationInputTarget::EditTimezone => {
                self.detail_draft.dirty = true;
                Some(&mut self.detail_draft.timezone)
            }
            AutomationInputTarget::EditTargetChat => {
                self.detail_draft.dirty = true;
                Some(&mut self.detail_draft.target_chat_id)
            }
            AutomationInputTarget::EditPrompt => {
                self.detail_draft.dirty = true;
                Some(&mut self.detail_draft.ai_prompt)
            }
            AutomationInputTarget::EditScript => {
                self.detail_draft.dirty = true;
                Some(&mut self.detail_draft.script_code)
            }
            AutomationInputTarget::EditParamValue(k) => {
                let key = k.clone();
                self.detail_draft.dirty = true;
                Some(self.detail_draft.params.entry(key).or_default())
            }
        }
    }

    pub fn push_text(&mut self, text: &str) -> bool {
        if let Some(buf) = self.active_input_mut() {
            buf.push_str(text);
            return true;
        }
        false
    }

    pub fn backspace(&mut self) -> bool {
        if let Some(buf) = self.active_input_mut() {
            buf.pop();
            return true;
        }
        false
    }

    pub fn clear_active_input(&mut self) {
        if let Some(buf) = self.active_input_mut() {
            buf.clear();
        }
    }

    pub fn is_multiline_input(&self) -> bool {
        matches!(
            self.active_input,
            AutomationInputTarget::CreateContent
                | AutomationInputTarget::EditPrompt
                | AutomationInputTarget::EditScript
        )
    }

    /// Returns items filtered by active filter pill and search query.
    pub fn filtered_items(&self) -> Vec<&AutomationEntry> {
        let q = self.search_query.trim().to_ascii_lowercase();
        self.items
            .iter()
            .filter(|item| match self.filter {
                AutomationFilterTab::All => true,
                AutomationFilterTab::ZeroToken => {
                    item.is_zero_token || item.source_plugin_app_id.is_some()
                }
                AutomationFilterTab::AiTasks => !item.is_zero_token,
                AutomationFilterTab::NeedsTakeover => item.has_pending_takeover,
            })
            .filter(|item| {
                if q.is_empty() {
                    return true;
                }
                item.name.to_ascii_lowercase().contains(&q)
                    || item.description.to_ascii_lowercase().contains(&q)
                    || item.workflow_id.to_ascii_lowercase().contains(&q)
                    || item
                        .source_plugin_app_id
                        .as_deref()
                        .is_some_and(|p| p.to_ascii_lowercase().contains(&q))
            })
            .collect()
    }

    pub fn count_needs_takeover(&self) -> usize {
        self.items.iter().filter(|it| it.has_pending_takeover).count()
    }

    pub fn selected_item(&self) -> Option<&AutomationEntry> {
        let id = self.selected_id.as_deref()?;
        self.items.iter().find(|it| it.workflow_id == id)
    }

    /// Synchronizes `detail_draft` from the currently selected `AutomationEntry`.
    pub fn sync_detail_draft_from_selected(&mut self, force: bool) {
        let Some(item) = self.selected_item().cloned() else {
            self.detail_draft = AutomationDetailDraft::default();
            return;
        };
        if !force
            && self.detail_draft.workflow_id == item.workflow_id
            && self.detail_draft.dirty
        {
            return;
        }
        self.detail_draft = AutomationDetailDraft {
            workflow_id: item.workflow_id,
            name: item.name,
            schedule_preset: Some(item.schedule_preset),
            cron_expr: item.schedule_cron,
            timezone: item.timezone,
            wake_catch_up: item.wake_catch_up,
            delivery_mode: item.delivery_mode,
            target_chat_id: item
                .target_chat_id
                .map(|c| c.to_string())
                .unwrap_or_default(),
            ai_prompt: item.ai_prompt.unwrap_or_default(),
            ai_model: item.ai_model.unwrap_or_default(),
            script_code: item.script_code.unwrap_or_default(),
            params: item.input_params,
            dirty: false,
        };
    }

    /// Hydrates all automations, schedules, run histories, PEP 723 metadata, and Vault key chips
    /// directly from Layer-1 [`FabushiWorkflowService`].
    pub fn hydrate_from_service(&mut self, svc: &FabushiWorkflowService, lang: &str) {
        let records = svc.list_workflows(None, None, false).unwrap_or_default();
        let all_runs = svc.list_runs(None, 80).unwrap_or_default();

        let mut runs_by_wf: BTreeMap<String, Vec<WorkflowRunState>> = BTreeMap::new();
        for run in all_runs {
            runs_by_wf
                .entry(run.workflow_id.clone())
                .or_default()
                .push(run);
        }

        let mut entries: Vec<AutomationEntry> = Vec::with_capacity(records.len());
        for rec in records {
            let wf_runs = runs_by_wf.remove(&rec.workflow_id).unwrap_or_default();
            entries.push(build_automation_entry(svc, rec, wf_runs, lang));
        }
        // Sort: pending takeover first, then enabled, then most recently updated.
        entries.sort_by(|a, b| {
            b.has_pending_takeover
                .cmp(&a.has_pending_takeover)
                .then_with(|| b.enabled.cmp(&a.enabled))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        self.items = entries;
        self.hydrated = true;

        let keep_selected = self
            .selected_id
            .as_deref()
            .is_some_and(|id| self.items.iter().any(|it| it.workflow_id == id));
        if !keep_selected {
            self.selected_id = self.items.first().map(|it| it.workflow_id.clone());
        }
        self.sync_detail_draft_from_selected(false);
    }

    /// Applies a UI action against `FabushiWorkflowService` and returns any host-level effect.
    pub fn apply_action(
        &mut self,
        action: AutomationStudioAction,
        svc: Option<&FabushiWorkflowService>,
        lang: &str,
    ) -> AutomationHostEffect {
        match action {
            AutomationStudioAction::Refresh => {
                if let Some(s) = svc {
                    self.hydrate_from_service(s, lang);
                }
                AutomationHostEffect::None
            }
            AutomationStudioAction::SetFilter(tab) => {
                self.filter = tab;
                AutomationHostEffect::None
            }
            AutomationStudioAction::SelectAutomation(id) => {
                self.create_draft.open = false;
                self.active_input = AutomationInputTarget::None;
                self.selected_id = Some(id);
                self.sync_detail_draft_from_selected(true);
                AutomationHostEffect::None
            }
            AutomationStudioAction::FocusInput(target) => {
                self.active_input = target;
                AutomationHostEffect::None
            }
            AutomationStudioAction::ClearSearch => {
                self.search_query.clear();
                if self.active_input == AutomationInputTarget::Search {
                    self.active_input = AutomationInputTarget::None;
                }
                AutomationHostEffect::None
            }
            AutomationStudioAction::OpenCreateModal { zero_token_script } => {
                self.create_draft = CreateAutomationDraft {
                    open: true,
                    is_zero_token_script: zero_token_script,
                    ..CreateAutomationDraft::default()
                };
                self.active_input = AutomationInputTarget::CreateName;
                AutomationHostEffect::None
            }
            AutomationStudioAction::CloseCreateModal => {
                self.create_draft.open = false;
                self.active_input = AutomationInputTarget::None;
                AutomationHostEffect::None
            }
            AutomationStudioAction::SetCreateMode { zero_token_script } => {
                self.create_draft.is_zero_token_script = zero_token_script;
                AutomationHostEffect::None
            }
            AutomationStudioAction::SetCreateInterpreter(interp) => {
                self.create_draft.interpreter = interp;
                AutomationHostEffect::None
            }
            AutomationStudioAction::SetCreateSchedulePreset(preset) => {
                self.create_draft.schedule_preset = preset;
                self.create_draft.cron_expr = preset.default_cron().unwrap_or("").to_string();
                AutomationHostEffect::None
            }
            AutomationStudioAction::ToggleCreateWakeCatchUp => {
                self.create_draft.wake_catch_up = !self.create_draft.wake_catch_up;
                AutomationHostEffect::None
            }
            AutomationStudioAction::SetCreateDeliveryMode(mode) => {
                self.create_draft.delivery_mode = mode;
                AutomationHostEffect::None
            }
            AutomationStudioAction::ApplyCreateStarter(starter_id) => {
                apply_starter_to_create_draft(&mut self.create_draft, starter_id, lang);
                AutomationHostEffect::None
            }
            AutomationStudioAction::SubmitCreate => {
                let Some(s) = svc else {
                    self.status_banner = Some((
                        tr_str(
                            lang,
                            "本地自动化引擎未就绪",
                            "Local Fabushi automation engine is unavailable",
                        )
                        .to_string(),
                        true,
                    ));
                    return AutomationHostEffect::None;
                };
                match create_automation_from_draft(s, &self.create_draft, lang) {
                    Ok(rec) => {
                        let new_id = rec.workflow_id.clone();
                        let new_name = rec.name.clone();
                        self.create_draft.open = false;
                        self.active_input = AutomationInputTarget::None;
                        self.hydrate_from_service(s, lang);
                        self.selected_id = Some(new_id);
                        self.sync_detail_draft_from_selected(true);
                        let msg = if lang.starts_with("zh") {
                            format!("已创建自动化「{new_name}」")
                        } else {
                            format!("Created automation \"{new_name}\"")
                        };
                        self.status_banner = Some((msg.clone(), false));
                        AutomationHostEffect::ChangedAndToast(msg)
                    }
                    Err(err) => {
                        self.status_banner = Some((err, true));
                        AutomationHostEffect::None
                    }
                }
            }
            AutomationStudioAction::ToggleEnabled {
                workflow_id,
                enabled,
            } => {
                let Some(s) = svc else {
                    return AutomationHostEffect::None;
                };
                let res = if enabled {
                    s.resume_workflow(&workflow_id)
                } else {
                    s.pause_workflow(&workflow_id)
                };
                match res {
                    Ok(rec) => {
                        self.hydrate_from_service(s, lang);
                        let msg = if lang.starts_with("zh") {
                            if enabled {
                                format!("已启用「{}」", rec.name)
                            } else {
                                format!("已暂停「{}」", rec.name)
                            }
                        } else if enabled {
                            format!("Enabled \"{}\"", rec.name)
                        } else {
                            format!("Paused \"{}\"", rec.name)
                        };
                        self.status_banner = Some((msg.clone(), false));
                        AutomationHostEffect::ChangedAndToast(msg)
                    }
                    Err(err) => {
                        self.status_banner = Some((err.to_string(), true));
                        AutomationHostEffect::None
                    }
                }
            }
            AutomationStudioAction::RunNow(workflow_id) => {
                if self.detail_draft.workflow_id == workflow_id && self.detail_draft.dirty {
                    if let Some(s) = svc {
                        let _ = self.save_detail_draft(s, lang);
                    }
                }
                self.running_workflow_id = Some(workflow_id.clone());
                let params = if self.detail_draft.workflow_id == workflow_id {
                    self.detail_draft.params.clone()
                } else {
                    BTreeMap::new()
                };
                AutomationHostEffect::RunWorkflow {
                    workflow_id,
                    dry_run: false,
                    params,
                }
            }
            AutomationStudioAction::DryRun(workflow_id) => {
                if self.detail_draft.workflow_id == workflow_id && self.detail_draft.dirty {
                    if let Some(s) = svc {
                        let _ = self.save_detail_draft(s, lang);
                    }
                }
                if let Some(item) = self.items.iter().find(|it| it.workflow_id == workflow_id) {
                    let perm_preview = build_permission_preview_summary(svc, item, lang);
                    self.dry_run_permission_preview
                        .insert(workflow_id.clone(), perm_preview);
                }
                self.running_workflow_id = Some(workflow_id.clone());
                let params = if self.detail_draft.workflow_id == workflow_id {
                    self.detail_draft.params.clone()
                } else {
                    BTreeMap::new()
                };
                AutomationHostEffect::RunWorkflow {
                    workflow_id,
                    dry_run: true,
                    params,
                }
            }
            AutomationStudioAction::DeleteAutomation(workflow_id) => {
                let Some(s) = svc else {
                    return AutomationHostEffect::None;
                };
                let name = self
                    .items
                    .iter()
                    .find(|i| i.workflow_id == workflow_id)
                    .map(|i| i.name.clone())
                    .unwrap_or_else(|| workflow_id.clone());
                match s.delete_workflow(&workflow_id) {
                    Ok(_) => {
                        self.hydrate_from_service(s, lang);
                        let msg = if lang.starts_with("zh") {
                            format!("已删除自动化「{name}」")
                        } else {
                            format!("Deleted automation \"{name}\"")
                        };
                        self.status_banner = Some((msg.clone(), false));
                        AutomationHostEffect::ChangedAndToast(msg)
                    }
                    Err(err) => {
                        self.status_banner = Some((err.to_string(), true));
                        AutomationHostEffect::None
                    }
                }
            }
            AutomationStudioAction::SetDetailSchedulePreset(preset) => {
                self.detail_draft.schedule_preset = Some(preset);
                self.detail_draft.cron_expr = preset.default_cron().unwrap_or("").to_string();
                self.detail_draft.dirty = true;
                if preset != AutomationSchedulePreset::Custom {
                    if let Some(s) = svc {
                        if let Ok(msg) = self.save_detail_draft(s, lang) {
                            return AutomationHostEffect::ChangedAndToast(msg);
                        }
                    }
                }
                AutomationHostEffect::None
            }
            AutomationStudioAction::ToggleDetailWakeCatchUp => {
                self.detail_draft.wake_catch_up = !self.detail_draft.wake_catch_up;
                self.detail_draft.dirty = true;
                if let Some(s) = svc {
                    if let Ok(msg) = self.save_detail_draft(s, lang) {
                        return AutomationHostEffect::ChangedAndToast(msg);
                    }
                }
                AutomationHostEffect::None
            }
            AutomationStudioAction::SetDetailDeliveryMode(mode) => {
                self.detail_draft.delivery_mode = mode;
                self.detail_draft.dirty = true;
                if mode != AutomationDeliveryMode::TargetChat {
                    if let Some(s) = svc {
                        if let Ok(msg) = self.save_detail_draft(s, lang) {
                            return AutomationHostEffect::ChangedAndToast(msg);
                        }
                    }
                }
                AutomationHostEffect::None
            }
            AutomationStudioAction::SetDetailAiModel(model) => {
                self.detail_draft.ai_model = model;
                self.detail_draft.dirty = true;
                if let Some(s) = svc {
                    if let Ok(msg) = self.save_detail_draft(s, lang) {
                        return AutomationHostEffect::ChangedAndToast(msg);
                    }
                }
                AutomationHostEffect::None
            }
            AutomationStudioAction::SaveDetailChanges => {
                let Some(s) = svc else {
                    return AutomationHostEffect::None;
                };
                match self.save_detail_draft(s, lang) {
                    Ok(msg) => AutomationHostEffect::ChangedAndToast(msg),
                    Err(err) => {
                        self.status_banner = Some((err, true));
                        AutomationHostEffect::None
                    }
                }
            }
            AutomationStudioAction::ToggleStepCodeExpanded(step_id) => {
                if !self.expanded_step_ids.remove(&step_id) {
                    self.expanded_step_ids.insert(step_id);
                }
                AutomationHostEffect::None
            }
            AutomationStudioAction::ToggleRunTraceExpanded(run_id) => {
                if !self.expanded_run_ids.remove(&run_id) {
                    self.expanded_run_ids.insert(run_id);
                }
                AutomationHostEffect::None
            }
            AutomationStudioAction::ResumeTakeover {
                run_id,
                workflow_id,
                approve,
            } => {
                self.running_workflow_id = Some(workflow_id.clone());
                AutomationHostEffect::ResumeTakeover {
                    run_id,
                    workflow_id,
                    approve,
                }
            }
            AutomationStudioAction::ApproveSelfHealPatch {
                workflow_id,
                run_id,
            } => {
                let Some(s) = svc else {
                    return AutomationHostEffect::None;
                };
                match apply_self_heal_proposal(s, &workflow_id, &run_id, lang) {
                    Ok(msg) => {
                        self.dismissed_heal_run_ids.insert(run_id);
                        self.hydrate_from_service(s, lang);
                        self.sync_detail_draft_from_selected(true);
                        self.status_banner = Some((msg.clone(), false));
                        AutomationHostEffect::ChangedAndToast(msg)
                    }
                    Err(err) => {
                        self.status_banner = Some((err, true));
                        AutomationHostEffect::None
                    }
                }
            }
            AutomationStudioAction::DismissSelfHealPatch { run_id } => {
                self.dismissed_heal_run_ids.insert(run_id);
                AutomationHostEffect::None
            }
            AutomationStudioAction::OpenInCanvas(workflow_id) => {
                self.selected_id = Some(workflow_id.clone());
                self.active_input = AutomationInputTarget::None;
                AutomationHostEffect::OpenInCanvas(workflow_id)
            }
            AutomationStudioAction::ImportPluginArchive => {
                AutomationHostEffect::ImportPluginArchive
            }
            AutomationStudioAction::OpenPluginUi(app_id) => {
                AutomationHostEffect::OpenPluginUi(app_id)
            }
            AutomationStudioAction::DistillToPluginZip(workflow_id) => {
                AutomationHostEffect::DistillToPluginZip(workflow_id)
            }
            AutomationStudioAction::ExportPluginZip(workflow_id) => {
                AutomationHostEffect::ExportPluginZip(workflow_id)
            }
            AutomationStudioAction::DismissBanner => {
                self.status_banner = None;
                AutomationHostEffect::None
            }
        }
    }

    fn save_detail_draft(
        &mut self,
        svc: &FabushiWorkflowService,
        lang: &str,
    ) -> Result<String, String> {
        let wf_id = self.detail_draft.workflow_id.clone();
        if wf_id.is_empty() {
            return Err(tr_str(lang, "未选择自动化任务", "No automation selected").to_string());
        }
        let rec = svc
            .get_workflow(&wf_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("workflow `{wf_id}` not found"))?;

        let new_name = {
            let trimmed = self.detail_draft.name.trim();
            if trimmed.is_empty() {
                rec.name.clone()
            } else {
                trimmed.to_string()
            }
        };
        let tz = {
            let t = self.detail_draft.timezone.trim();
            if t.is_empty() {
                "Asia/Shanghai".to_string()
            } else {
                t.to_string()
            }
        };
        let schedule = if self.detail_draft.schedule_preset == Some(AutomationSchedulePreset::Manual)
            || self.detail_draft.cron_expr.trim().is_empty()
        {
            None
        } else {
            let spec = ScheduleSpec::Cron {
                expression: self.detail_draft.cron_expr.trim().to_string(),
                timezone: Some(tz),
            };
            validate_schedule_spec(&spec).map_err(|e| e.to_string())?;
            Some(spec)
        };
        let misfire_policy = if self.detail_draft.wake_catch_up {
            MisfirePolicy::RunOnceOnWake {
                misfire_grace_secs: None,
            }
        } else {
            MisfirePolicy::Skip
        };
        let (deliver_to_chat, target_chat_id) = match self.detail_draft.delivery_mode {
            AutomationDeliveryMode::DesktopNotify => (true, None),
            AutomationDeliveryMode::TargetChat => {
                let cid = self
                    .detail_draft
                    .target_chat_id
                    .trim()
                    .parse::<i64>()
                    .ok()
                    .filter(|&v| v > 0);
                (true, cid)
            }
            AutomationDeliveryMode::SilentRecord => (false, None),
        };

        let mut updated_wf = rec.workflow.clone();
        updated_wf.name = new_name.clone();
        for node in &mut updated_wf.nodes {
            match &mut node.kind {
                FlowNodeKind::AiStep {
                    prompt_template,
                    model,
                    ..
                } => {
                    let p = self.detail_draft.ai_prompt.trim();
                    if !p.is_empty() {
                        *prompt_template = p.to_string();
                    }
                    let m = self.detail_draft.ai_model.trim();
                    *model = (!m.is_empty()).then(|| m.to_string());
                }
                FlowNodeKind::Run { ops, .. } => {
                    for op in ops.iter_mut() {
                        match op {
                            RunOp::ShellScript { inline_script, .. } => {
                                if !self.detail_draft.script_code.trim().is_empty() {
                                    *inline_script = Some(self.detail_draft.script_code.clone());
                                }
                            }
                            RunOp::BrowserScript { params, .. }
                            | RunOp::ComputerScript { params, .. }
                            | RunOp::WasmAutomation { params, .. }
                            | RunOp::PluginInvoke { params, .. } => {
                                for (k, v) in &self.detail_draft.params {
                                    params.insert(k.clone(), v.clone());
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }

        svc.update_workflow(
            &wf_id,
            UpdateWorkflowInput {
                name: Some(new_name.clone()),
                description: None,
                mode: None,
                workflow: Some(updated_wf),
                schedule: Some(schedule),
                misfire_policy: Some(misfire_policy),
                enabled: None,
                target_chat_id: Some(target_chat_id),
                deliver_to_chat: Some(deliver_to_chat),
                owner_bot_id: None,
                ..Default::default()
            },
        )
        .map_err(|e| e.to_string())?;

        self.detail_draft.dirty = false;
        self.active_input = AutomationInputTarget::None;
        self.hydrate_from_service(svc, lang);
        self.sync_detail_draft_from_selected(true);
        let msg = if lang.starts_with("zh") {
            format!("已保存「{new_name}」配置")
        } else {
            format!("Saved \"{new_name}\"")
        };
        self.status_banner = Some((msg.clone(), false));
        Ok(msg)
    }

    /// Records the completion of an async run/dry-run/resume and re-hydrates from `svc`.
    pub fn finish_async_run(
        &mut self,
        svc: &FabushiWorkflowService,
        workflow_id: &str,
        result: Result<WorkflowRunReport, String>,
        lang: &str,
    ) -> String {
        if self.running_workflow_id.as_deref() == Some(workflow_id) {
            self.running_workflow_id = None;
        }
        self.hydrate_from_service(svc, lang);
        match result {
            Ok(report) => {
                let badge = AutomationRunBadge::from_status(Some(report.status));
                let mode_tag = if report.dry_run { "Dry-Run" } else { "Live" };
                let tok_tag = if report.llm_tokens_used == 0 {
                    "0 Token".to_string()
                } else {
                    format!("{} Token", report.llm_tokens_used)
                };
                if report.dry_run {
                    if let Some(item) = self.items.iter().find(|it| it.workflow_id == workflow_id) {
                        let preview = format!(
                            "{} · {} ({}ms, {})",
                            build_permission_preview_summary(Some(svc), item, lang),
                            badge.label(lang),
                            report.duration_ms,
                            tok_tag
                        );
                        self.dry_run_permission_preview
                            .insert(workflow_id.to_string(), preview);
                    }
                }
                let is_err = badge == AutomationRunBadge::Failed;
                let msg = format!(
                    "[{}] {} · {} · {}ms",
                    mode_tag,
                    badge.label(lang),
                    tok_tag,
                    report.duration_ms
                );
                self.status_banner = Some((msg.clone(), is_err));
                msg
            }
            Err(err) => {
                self.status_banner = Some((err.clone(), true));
                err
            }
        }
    }
}

/// Applies one of our built-in clean starter templates into `CreateAutomationDraft`.
fn apply_starter_to_create_draft(draft: &mut CreateAutomationDraft, starter_id: &str, lang: &str) {
    let is_zh = lang.starts_with("zh");
    match starter_id {
        "morning_brief" => {
            draft.is_zero_token_script = false;
            draft.name = if is_zh { "晨间简报" } else { "Morning Brief" }.to_string();
            draft.schedule_preset = AutomationSchedulePreset::Daily;
            draft.cron_expr = "0 8 * * *".to_string();
            draft.wake_catch_up = true;
            draft.delivery_mode = AutomationDeliveryMode::DesktopNotify;
            draft.content = if is_zh {
                "查找过去一天关于 AI、初创公司的重要新闻。提炼最重要的 5 条，每条一行并附原始链接。"
            } else {
                "Find the top 5 AI and startup news stories from the past 24 hours. Output one crisp line per story with links."
            }
            .to_string();
        }
        "zero_token_health" => {
            draft.is_zero_token_script = true;
            draft.interpreter = "python3".to_string();
            draft.name = if is_zh {
                "站点健康巡检 (0-Token)"
            } else {
                "Site Health Watch (0-Token)"
            }
            .to_string();
            draft.schedule_preset = AutomationSchedulePreset::Hourly;
            draft.cron_expr = "0 * * * *".to_string();
            draft.wake_catch_up = false;
            draft.delivery_mode = AutomationDeliveryMode::DesktopNotify;
            draft.content = r#"# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///
import json, os, sys

state_path = os.environ.get("FABUSHI_STATE_FILE")
out_path = os.environ.get("FABUSHI_OUTPUT")
state = json.loads(open(state_path).read()) if state_path and os.path.exists(state_path) else {}
prev_ok = state.get("healthy", True)
cur_ok = True
if state_path:
    open(state_path, "w").write(json.dumps({"healthy": cur_ok}))
if cur_ok == prev_ok:
    if out_path:
        open(out_path, "w").write(json.dumps({"status": "skipped", "summary": "状态无变化，静默跳过"}))
    sys.exit(10)
if out_path:
    open(out_path, "w").write(json.dumps({"status": "ok", "summary": "健康状态发生变化", "notify": True}))
"#
            .to_string();
        }
        "monthly_bill_check" => {
            draft.is_zero_token_script = true;
            draft.interpreter = "python3".to_string();
            draft.name = if is_zh {
                "月度账单巡检 (0-Token)"
            } else {
                "Monthly Billing Check (0-Token)"
            }
            .to_string();
            draft.schedule_preset = AutomationSchedulePreset::Monthly;
            draft.cron_expr = "0 9 1 * *".to_string();
            draft.wake_catch_up = true;
            draft.delivery_mode = AutomationDeliveryMode::DesktopNotify;
            draft.content = r#"# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///
import json, os

out_path = os.environ.get("FABUSHI_OUTPUT")
payload = {
    "status": "ok",
    "summary": "本月账单核对完成，未发现异常扣费。",
    "notify": True,
}
if out_path:
    open(out_path, "w").write(json.dumps(payload, ensure_ascii=False))
else:
    print(json.dumps(payload, ensure_ascii=False))
"#
            .to_string();
        }
        _ => {}
    }
}

fn create_automation_from_draft(
    svc: &FabushiWorkflowService,
    draft: &CreateAutomationDraft,
    lang: &str,
) -> Result<WorkflowRecord, String> {
    let content = draft.content.trim();
    if content.is_empty() {
        return Err(tr_str(
            lang,
            "请填写 AI 任务指令或 0-Token 脚本内容",
            "Please enter an AI prompt or 0-Token script",
        )
        .to_string());
    }
    let name = {
        let trimmed = draft.name.trim();
        if trimmed.is_empty() {
            content.chars().take(28).collect::<String>()
        } else {
            trimmed.to_string()
        }
    };
    let tz = {
        let t = draft.timezone.trim();
        if t.is_empty() {
            "Asia/Shanghai".to_string()
        } else {
            t.to_string()
        }
    };
    let schedule = if draft.schedule_preset == AutomationSchedulePreset::Manual
        || draft.cron_expr.trim().is_empty()
    {
        None
    } else {
        let spec = ScheduleSpec::Cron {
            expression: draft.cron_expr.trim().to_string(),
            timezone: Some(tz),
        };
        validate_schedule_spec(&spec).map_err(|e| e.to_string())?;
        Some(spec)
    };
    let misfire_policy = if draft.wake_catch_up {
        MisfirePolicy::RunOnceOnWake {
            misfire_grace_secs: None,
        }
    } else {
        MisfirePolicy::Skip
    };
    let (deliver_to_chat, target_chat_id) = match draft.delivery_mode {
        AutomationDeliveryMode::DesktopNotify => (true, None),
        AutomationDeliveryMode::TargetChat => (
            true,
            draft
                .target_chat_id
                .trim()
                .parse::<i64>()
                .ok()
                .filter(|&v| v > 0),
        ),
        AutomationDeliveryMode::SilentRecord => (false, None),
    };

    if draft.is_zero_token_script {
        let interp = if draft.interpreter.trim().is_empty() {
            "python3".to_string()
        } else {
            draft.interpreter.trim().to_string()
        };
        svc.create_quick_script_workflow(QuickScriptWorkflowRequest {
            workflow_id: None,
            name: name.clone(),
            description: format!("Fabushi 0-Token Automation ({interp}): {name}"),
            owner_bot_id: None,
            owner_user_id: None,
            target_chat_id,
            deliver_to_chat,
            interpreter: Some(interp),
            inline_script: Some(content.to_string()),
            program: None,
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            timeout_secs: Some(60),
            schedule,
            misfire_policy,
            enabled: true,
        })
        .map_err(|e| e.to_string())
    } else {
        let wf_id = format!("auto_{}", Uuid::new_v4().simple());
        let trigger_src = if schedule.is_some() {
            "schedule"
        } else {
            "manual"
        };
        let workflow = DurableWorkflow::ai_prompt(
            wf_id,
            name.clone(),
            trigger_src,
            content.to_string(),
            None,
            None,
        );
        svc.create_workflow(CreateWorkflowInput {
            owner_bot_id: None,
            owner_user_id: None,
            target_chat_id,
            deliver_to_chat,
            mode: WorkflowExecutionMode::AiPrompt,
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
}

fn apply_self_heal_proposal(
    svc: &FabushiWorkflowService,
    workflow_id: &str,
    run_id: &str,
    lang: &str,
) -> Result<String, String> {
    let run = svc
        .get_run(run_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("run `{run_id}` not found"))?;
    let proposal = run
        .self_heal_proposal
        .ok_or_else(|| "no self-heal proposal on run".to_string())?;
    let rec = svc
        .get_workflow(workflow_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("workflow `{workflow_id}` not found"))?;
    let mut updated_wf = rec.workflow.clone();
    if let Some(slot) = updated_wf
        .nodes
        .iter_mut()
        .find(|n| n.id == proposal.failed_node_id)
    {
        *slot = proposal.patched_node;
    } else {
        updated_wf.nodes.push(proposal.patched_node);
    }
    svc.update_workflow(
        workflow_id,
        UpdateWorkflowInput {
            workflow: Some(updated_wf),
            owner_bot_id: None,
            ..Default::default()
        },
    )
    .map_err(|e| e.to_string())?;
    Ok(if lang.starts_with("zh") {
        format!("已应用 AI 自愈补丁至节点 `{}`", proposal.failed_node_id)
    } else {
        format!(
            "Applied AI self-heal patch to node `{}`",
            proposal.failed_node_id
        )
    })
}

/// Parses inline PEP 723 script metadata (`# /// script ... # ///`) for UI dependency badges
/// using the single authoritative Layer-1 parser in `fabushi_harness`.
pub fn parse_pep723_header_preview(source: &str) -> (Option<String>, Vec<String>) {
    match fabushi_harness::workflows::script_store::parse_pep723_metadata(source) {
        Ok(Some(meta)) => (meta.requires_python, meta.dependencies),
        _ => (None, Vec::new()),
    }
}

/// Scans workflow nodes for Vault secret key references (`{{secrets.KEY}}` or `FABUSHI_SECRET_*`)
/// returning ONLY secret key identifiers (NEVER plaintext secret values).
pub fn extract_vault_secret_keys(wf: &DurableWorkflow) -> Vec<String> {
    let mut keys = BTreeSet::new();
    if let Ok(serialized) = serde_json::to_string(wf) {
        let mut cursor = serialized.as_str();
        while let Some(idx) = cursor.find("{{secrets.") {
            let after = &cursor[idx + "{{secrets.".len()..];
            if let Some(end) = after.find("}}") {
                let key = after[..end].trim();
                if !key.is_empty() && key.len() <= 64 {
                    keys.insert(key.to_string());
                }
                cursor = &after[end + 2..];
            } else {
                break;
            }
        }
        let mut cursor_env = serialized.as_str();
        while let Some(idx) = cursor_env.find("FABUSHI_SECRET_") {
            let after = &cursor_env[idx..];
            let token: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if token.len() > "FABUSHI_SECRET_".len() {
                keys.insert(token);
            }
            cursor_env = &after["FABUSHI_SECRET_".len()..];
        }
    }
    keys.into_iter().collect()
}

/// Formats a [`ScheduleSpec`] + [`MisfirePolicy`] into crisp human-readable prose
/// (e.g. `"每天 08:00 · 唤醒补跑"` / `"Every day 08:00 · Wake catch-up"`).
pub fn format_human_schedule(
    schedule: Option<&ScheduleSpec>,
    misfire: &MisfirePolicy,
    lang: &str,
) -> (AutomationSchedulePreset, String, String, String) {
    let is_zh = lang.starts_with("zh");
    let wake_catch_up = !matches!(misfire, MisfirePolicy::Skip);
    let wake_suffix = if wake_catch_up {
        tr_str(lang, " · 唤醒补跑", " · Wake catch-up")
    } else {
        ""
    };
    match schedule {
        None => (
            AutomationSchedulePreset::Manual,
            String::new(),
            "Asia/Shanghai".to_string(),
            tr_str(lang, "仅手动触发", "Manual only").to_string(),
        ),
        Some(ScheduleSpec::Cron {
            expression,
            timezone,
        }) => {
            let tz = timezone
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Asia/Shanghai".to_string());
            let parts: Vec<&str> = expression.split_whitespace().collect();
            let (preset, base) = if parts.len() == 5 {
                let (min, hour, dom, mon, dow) =
                    (parts[0], parts[1], parts[2], parts[3], parts[4]);
                if hour == "*" && dom == "*" && mon == "*" && dow == "*" && min.parse::<u8>().is_ok()
                {
                    let mm = min.parse::<u8>().unwrap_or(0);
                    let txt = if is_zh {
                        format!("每小时 :{mm:02}")
                    } else {
                        format!("Hourly :{mm:02}")
                    };
                    (AutomationSchedulePreset::Hourly, txt)
                } else if dom == "*"
                    && mon == "*"
                    && dow == "*"
                    && hour.parse::<u8>().is_ok()
                    && min.parse::<u8>().is_ok()
                {
                    let hh = hour.parse::<u8>().unwrap_or(8);
                    let mm = min.parse::<u8>().unwrap_or(0);
                    let txt = if is_zh {
                        format!("每天 {hh:02}:{mm:02}")
                    } else {
                        format!("Daily {hh:02}:{mm:02}")
                    };
                    (AutomationSchedulePreset::Daily, txt)
                } else if dom == "*"
                    && mon == "*"
                    && dow != "*"
                    && hour.parse::<u8>().is_ok()
                    && min.parse::<u8>().is_ok()
                {
                    let hh = hour.parse::<u8>().unwrap_or(9);
                    let mm = min.parse::<u8>().unwrap_or(0);
                    let dow_lbl = match dow {
                        "1" => tr_str(lang, "周一", "Mon"),
                        "2" => tr_str(lang, "周二", "Tue"),
                        "3" => tr_str(lang, "周三", "Wed"),
                        "4" => tr_str(lang, "周四", "Thu"),
                        "5" => tr_str(lang, "周五", "Fri"),
                        "6" => tr_str(lang, "周六", "Sat"),
                        "0" | "7" => tr_str(lang, "周日", "Sun"),
                        "1-5" => tr_str(lang, "工作日", "Weekdays"),
                        _ => dow,
                    };
                    let txt = if is_zh {
                        format!("每{dow_lbl} {hh:02}:{mm:02}")
                    } else {
                        format!("Every {dow_lbl} {hh:02}:{mm:02}")
                    };
                    (AutomationSchedulePreset::Weekly, txt)
                } else if mon == "*"
                    && dow == "*"
                    && dom.parse::<u8>().is_ok()
                    && hour.parse::<u8>().is_ok()
                    && min.parse::<u8>().is_ok()
                {
                    let d = dom.parse::<u8>().unwrap_or(1);
                    let hh = hour.parse::<u8>().unwrap_or(9);
                    let mm = min.parse::<u8>().unwrap_or(0);
                    let txt = if is_zh {
                        format!("每月 {d} 日 {hh:02}:{mm:02}")
                    } else {
                        format!("Monthly #{d} {hh:02}:{mm:02}")
                    };
                    (AutomationSchedulePreset::Monthly, txt)
                } else {
                    (AutomationSchedulePreset::Custom, expression.clone())
                }
            } else {
                (AutomationSchedulePreset::Custom, expression.clone())
            };
            (
                preset,
                expression.clone(),
                tz,
                format!("{base}{wake_suffix}"),
            )
        }
        Some(ScheduleSpec::Interval { every_ms, .. }) => {
            let secs = (*every_ms / 1000).max(1);
            let txt = if secs >= 3600 && secs % 3600 == 0 {
                let h = secs / 3600;
                if is_zh {
                    format!("每 {h} 小时{wake_suffix}")
                } else {
                    format!("Every {h}h{wake_suffix}")
                }
            } else if secs >= 60 && secs % 60 == 0 {
                let m = secs / 60;
                if is_zh {
                    format!("每 {m} 分钟{wake_suffix}")
                } else {
                    format!("Every {m}m{wake_suffix}")
                }
            } else if is_zh {
                format!("每 {secs} 秒{wake_suffix}")
            } else {
                format!("Every {secs}s{wake_suffix}")
            };
            (
                AutomationSchedulePreset::Custom,
                format!("every:{secs}s"),
                "Asia/Shanghai".to_string(),
                txt,
            )
        }
        Some(ScheduleSpec::OnceAt { run_at_ms }) => {
            let ts = fabushi_harness::format_schedule_timestamp(*run_at_ms, None)
                .unwrap_or_else(|_| format!("{run_at_ms}ms"));
            let txt = if is_zh {
                format!("单次 {ts}")
            } else {
                format!("Once at {ts}")
            };
            (
                AutomationSchedulePreset::Custom,
                ts,
                "Asia/Shanghai".to_string(),
                txt,
            )
        }
    }
}

fn build_permission_preview_summary(
    svc: Option<&FabushiWorkflowService>,
    item: &AutomationEntry,
    lang: &str,
) -> String {
    let is_zh = lang.starts_with("zh");
    if let Some(s) = svc {
        let perms = s.inspect_workflow_permissions(
            &item.workflow,
            item.mode,
            item.deliver_to_chat,
            item.source_plugin_app_id.as_deref(),
            item.source_plugin_automation_id.as_deref(),
            item.has_plugin_ui,
        );
        let mut tags: Vec<String> = Vec::new();
        if perms.strictly_zero_token {
            tags.push("0-Token".to_string());
        }
        if perms.requires_desktop_local_script {
            tags.push(tr_str(lang, "本地脚本沙盒", "Local Script Sandbox").to_string());
        }
        if perms.requires_workspace_write {
            tags.push(tr_str(lang, "工作区写入", "Workspace Write").to_string());
        }
        if perms.requires_browser {
            tags.push(tr_str(lang, "浏览器", "Browser").to_string());
        }
        if perms.requires_computer_use {
            tags.push(tr_str(lang, "桌面 CUA", "Computer CUA").to_string());
        }
        if perms.requires_wasm_plugin {
            tags.push("WASM".to_string());
        }
        if perms.requires_ai_step {
            tags.push(tr_str(lang, "AI 独立步骤 (≤8 轮)", "Isolated AI Step (≤8 turns)").to_string());
        }
        if !perms.plugin_app_ids.is_empty() {
            tags.push(format!("🔌 {}", perms.plugin_app_ids.join(", ")));
        }
        if !perms.http_hosts.is_empty() {
            tags.push(format!("HTTP: {}", perms.http_hosts.join(", ")));
        }
        if !perms.secret_keys.is_empty() {
            tags.push(format!("🔒 {}", perms.secret_keys.join(", ")));
        }
        if !perms.pep723_dependencies.is_empty() {
            tags.push(format!("PEP 723: {}", perms.pep723_dependencies.join(", ")));
        }
        let prefix = tr_str(lang, "权限预检:", "Permissions:");
        return format!("{prefix} {}", tags.join(" · "));
    }
    if item.is_zero_token {
        let mut caps = Vec::new();
        for step in &item.linear_steps {
            if !caps.contains(&step.kind_badge) {
                caps.push(step.kind_badge.clone());
            }
        }
        let sec = if item.vault_secret_keys.is_empty() {
            tr_str(lang, "无密钥依赖", "No Vault secrets").to_string()
        } else if is_zh {
            format!("Vault 密钥: {}", item.vault_secret_keys.join(", "))
        } else {
            format!("Vault secrets: {}", item.vault_secret_keys.join(", "))
        };
        if is_zh {
            format!("权限预检: 0-Token 沙盒 · {} · {}", caps.join(" / "), sec)
        } else {
            format!(
                "Permission preview: 0-Token sandbox · {} · {}",
                caps.join(" / "),
                sec
            )
        }
    } else if is_zh {
        "权限预检: AI 独立执行域 (已锁定防递归工具策略 · 最大 8 轮 · 仅使用绑定模型)".to_string()
    } else {
        "Permission preview: Isolated AI step (anti-recursion tool policy · max 8 turns)"
            .to_string()
    }
}

fn build_automation_entry(
    svc: &FabushiWorkflowService,
    rec: WorkflowRecord,
    wf_runs: Vec<WorkflowRunState>,
    lang: &str,
) -> AutomationEntry {
    let has_ai_step = rec.workflow.has_ai_step();
    let is_zero_token = rec.mode.is_strictly_zero_token() && !has_ai_step;
    let wake_catch_up = !matches!(rec.misfire_policy, MisfirePolicy::Skip);
    let (schedule_preset, schedule_cron, timezone, schedule_human) =
        format_human_schedule(rec.schedule.as_ref(), &rec.misfire_policy, lang);

    let next_run_label = if rec.enabled {
        let job_id = format!("wfjob_{}", rec.workflow_id);
        svc.scheduler()
            .get_job(&job_id)
            .ok()
            .flatten()
            .and_then(|job| job.next_run_at_ms)
            .and_then(|ms| {
                fabushi_harness::format_schedule_timestamp(ms, Some(&timezone)).ok()
            })
            .or_else(|| {
                rec.schedule.as_ref().and_then(|spec| {
                    svc.preview_schedule(spec, 1)
                        .ok()
                        .and_then(|v| v.into_iter().next())
                        .map(|p| p.rfc3339)
                })
            })
    } else {
        None
    };

    let delivery_mode = if !rec.deliver_to_chat {
        AutomationDeliveryMode::SilentRecord
    } else if rec.target_chat_id.is_some() {
        AutomationDeliveryMode::TargetChat
    } else {
        AutomationDeliveryMode::DesktopNotify
    };

    let mut ai_prompt = None;
    let mut ai_model = None;
    let mut script_interpreter = None;
    let mut script_code = None;
    let mut pep723_requires_python = None;
    let mut pep723_dependencies = Vec::new();
    let mut input_params = BTreeMap::new();
    let mut bound_plugin_set = BTreeSet::new();
    let vault_secret_keys = extract_vault_secret_keys(&rec.workflow);

    let mut linear_steps = Vec::new();
    // 1. Trigger card
    linear_steps.push(AutomationLinearStep {
        step_id: "step_trigger".to_string(),
        kind_badge: tr_str(lang, "触发器", "Trigger").to_string(),
        title: schedule_human.clone(),
        subtitle: format!(
            "{} · {}",
            timezone,
            if wake_catch_up {
                tr_str(lang, "休眠唤醒补跑", "Wake catch-up")
            } else {
                tr_str(lang, "跳过过期触发", "Skip missed")
            }
        ),
        code_preview: None,
        pep723_requires_python: None,
        pep723_dependencies: Vec::new(),
        vault_secret_keys: Vec::new(),
        bound_plugin_badges: Vec::new(),
        params: BTreeMap::new(),
        is_zero_token: true,
    });

    // 2. Execution step cards
    for node in &rec.workflow.nodes {
        match &node.kind {
            FlowNodeKind::Trigger { .. } => {}
            FlowNodeKind::AiStep {
                prompt_template,
                model,
                bound_plugin_app_ids,
                bound_plugin_automation_id,
                ..
            } => {
                if ai_prompt.is_none() {
                    ai_prompt = Some(prompt_template.clone());
                    ai_model = model.clone();
                }
                let mut step_plugins = Vec::new();
                for pid in bound_plugin_app_ids {
                    if !pid.trim().is_empty() {
                        bound_plugin_set.insert(pid.clone());
                        let chip = match bound_plugin_automation_id.as_deref().filter(|s| !s.trim().is_empty()) {
                            Some(aid) => format!("{pid}::{aid}"),
                            None => pid.clone(),
                        };
                        step_plugins.push(chip);
                    }
                }
                linear_steps.push(AutomationLinearStep {
                    step_id: node.id.clone(),
                    kind_badge: tr_str(lang, "AI 推理", "AI Step").to_string(),
                    title: node.title.clone(),
                    subtitle: model
                        .clone()
                        .unwrap_or_else(|| tr_str(lang, "默认配置模型", "Default Model").to_string()),
                    code_preview: Some(prompt_template.clone()),
                    pep723_requires_python: None,
                    pep723_dependencies: Vec::new(),
                    vault_secret_keys: Vec::new(),
                    bound_plugin_badges: step_plugins,
                    params: BTreeMap::new(),
                    is_zero_token: false,
                });
            }
            FlowNodeKind::Approval { reason_template } => {
                linear_steps.push(AutomationLinearStep {
                    step_id: node.id.clone(),
                    kind_badge: tr_str(lang, "人工审批", "Approval").to_string(),
                    title: node.title.clone(),
                    subtitle: reason_template.clone(),
                    code_preview: None,
                    pep723_requires_python: None,
                    pep723_dependencies: Vec::new(),
                    vault_secret_keys: Vec::new(),
                    bound_plugin_badges: Vec::new(),
                    params: BTreeMap::new(),
                    is_zero_token: true,
                });
            }
            FlowNodeKind::Run { ops, .. } => {
                for (op_idx, op) in ops.iter().enumerate() {
                    let sid = format!("{}_{}", node.id, op_idx);
                    match op {
                        RunOp::ShellScript {
                            program,
                            interpreter,
                            inline_script,
                            ..
                        } => {
                            let interp = interpreter
                                .clone()
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or_else(|| {
                                    if program.trim().is_empty() {
                                        "sh".to_string()
                                    } else {
                                        program.clone()
                                    }
                                });
                            let code = inline_script.clone().unwrap_or_else(|| program.clone());
                            let (req_py, deps) = parse_pep723_header_preview(&code);
                            if script_code.is_none() {
                                script_interpreter = Some(interp.clone());
                                script_code = Some(code.clone());
                                pep723_requires_python = req_py.clone();
                                pep723_dependencies = deps.clone();
                            }
                            linear_steps.push(AutomationLinearStep {
                                step_id: sid,
                                kind_badge: format!("Script ({interp}) · 0-Token"),
                                title: node.title.clone(),
                                subtitle: if !deps.is_empty() {
                                    format!("PEP 723 · {} deps", deps.len())
                                } else {
                                    "fabushi.automation/v1".to_string()
                                },
                                code_preview: Some(code),
                                pep723_requires_python: req_py,
                                pep723_dependencies: deps,
                                vault_secret_keys: vault_secret_keys.clone(),
                                bound_plugin_badges: Vec::new(),
                                params: BTreeMap::new(),
                                is_zero_token: true,
                            });
                        }
                        RunOp::BrowserScript { app, params, .. } => {
                            for (k, v) in params {
                                input_params.insert(k.clone(), v.clone());
                            }
                            linear_steps.push(AutomationLinearStep {
                                step_id: sid,
                                kind_badge: tr_str(lang, "浏览器 · 0-Token", "Browser · 0-Token")
                                    .to_string(),
                                title: app.name.clone(),
                                subtitle: format!(
                                    "{} {} · {}",
                                    app.steps.len(),
                                    tr_str(lang, "个确定性步骤", "deterministic steps"),
                                    app.target_domains.join(", ")
                                ),
                                code_preview: serde_json::to_string_pretty(&app.steps).ok(),
                                pep723_requires_python: None,
                                pep723_dependencies: Vec::new(),
                                vault_secret_keys: vault_secret_keys.clone(),
                                bound_plugin_badges: Vec::new(),
                                params: params.clone(),
                                is_zero_token: true,
                            });
                        }
                        RunOp::ComputerScript { app, params, .. } => {
                            for (k, v) in params {
                                input_params.insert(k.clone(), v.clone());
                            }
                            linear_steps.push(AutomationLinearStep {
                                step_id: sid,
                                kind_badge: tr_str(lang, "桌面 CUA · 0-Token", "Computer · 0-Token")
                                    .to_string(),
                                title: app.name.clone(),
                                subtitle: format!(
                                    "{} · {} {}",
                                    app.target_app.as_deref().unwrap_or("Desktop"),
                                    app.steps.len(),
                                    tr_str(lang, "步", "steps")
                                ),
                                code_preview: serde_json::to_string_pretty(&app.steps).ok(),
                                pep723_requires_python: None,
                                pep723_dependencies: Vec::new(),
                                vault_secret_keys: vault_secret_keys.clone(),
                                bound_plugin_badges: Vec::new(),
                                params: params.clone(),
                                is_zero_token: true,
                            });
                        }
                        RunOp::HttpFetch { method, url, .. } => {
                            linear_steps.push(AutomationLinearStep {
                                step_id: sid,
                                kind_badge: "HTTP · 0-Token".to_string(),
                                title: format!("{method} {url}"),
                                subtitle: tr_str(lang, "SSRF 安全网络请求", "Safe HTTP Policy")
                                    .to_string(),
                                code_preview: None,
                                pep723_requires_python: None,
                                pep723_dependencies: Vec::new(),
                                vault_secret_keys: vault_secret_keys.clone(),
                                bound_plugin_badges: Vec::new(),
                                params: BTreeMap::new(),
                                is_zero_token: true,
                            });
                        }
                        RunOp::ToolCall { tool_name, args, .. } => {
                            linear_steps.push(AutomationLinearStep {
                                step_id: sid,
                                kind_badge: "Tool / MCP · 0-Token".to_string(),
                                title: tool_name.clone(),
                                subtitle: tr_str(lang, "确定性工具调用", "Deterministic Tool")
                                    .to_string(),
                                code_preview: serde_json::to_string_pretty(args).ok(),
                                pep723_requires_python: None,
                                pep723_dependencies: Vec::new(),
                                vault_secret_keys: Vec::new(),
                                bound_plugin_badges: Vec::new(),
                                params: BTreeMap::new(),
                                is_zero_token: true,
                            });
                        }
                        RunOp::WasmAutomation {
                            app_id,
                            automation_id,
                            params,
                            ..
                        } => {
                            if !app_id.trim().is_empty() {
                                bound_plugin_set.insert(app_id.clone());
                            }
                            for (k, v) in params {
                                input_params.insert(k.clone(), v.clone());
                            }
                            linear_steps.push(AutomationLinearStep {
                                step_id: sid,
                                kind_badge: "WASM · 0-Token".to_string(),
                                title: format!("{app_id}::{automation_id}"),
                                subtitle: tr_str(
                                    lang,
                                    "跨平台 wasmi 沙盒无头执行",
                                    "Cross-platform wasmi sandboxed headless execution",
                                )
                                .to_string(),
                                code_preview: serde_json::to_string_pretty(params).ok(),
                                pep723_requires_python: None,
                                pep723_dependencies: Vec::new(),
                                vault_secret_keys: Vec::new(),
                                bound_plugin_badges: vec![format!("{app_id}::{automation_id}")],
                                params: params.clone(),
                                is_zero_token: true,
                            });
                        }
                        RunOp::PluginInvoke {
                            app_id,
                            automation_id,
                            params,
                            ..
                        } => {
                            if !app_id.trim().is_empty() {
                                bound_plugin_set.insert(app_id.clone());
                            }
                            for (k, v) in params {
                                input_params.insert(k.clone(), v.clone());
                            }
                            let target_label = match automation_id
                                .as_deref()
                                .filter(|s| !s.trim().is_empty())
                            {
                                Some(aid) => format!("{app_id}::{aid}"),
                                None => app_id.clone(),
                            };
                            linear_steps.push(AutomationLinearStep {
                                step_id: sid,
                                kind_badge: tr_str(lang, "🔌 插件应用 · 0-Token", "🔌 Plugin App · 0-Token")
                                    .to_string(),
                                title: format!("🔌 {target_label}"),
                                subtitle: tr_str(
                                    lang,
                                    "调用已安装 .zip 插件自动化（自动承接上游数据 · 支持 exit 0/10/20）",
                                    "Invokes installed .zip plugin automation (upstream payload + exit 0/10/20)",
                                )
                                .to_string(),
                                code_preview: (!params.is_empty())
                                    .then(|| serde_json::to_string_pretty(params).ok())
                                    .flatten(),
                                pep723_requires_python: None,
                                pep723_dependencies: Vec::new(),
                                vault_secret_keys: Vec::new(),
                                bound_plugin_badges: vec![target_label],
                                params: params.clone(),
                                is_zero_token: true,
                            });
                        }
                        other => {
                            let label = serde_json::to_value(other)
                                .ok()
                                .and_then(|v| v.get("op").and_then(Value::as_str).map(str::to_string))
                                .unwrap_or_else(|| "op".to_string());
                            linear_steps.push(AutomationLinearStep {
                                step_id: sid,
                                kind_badge: format!("{label} · 0-Token"),
                                title: node.title.clone(),
                                subtitle: label,
                                code_preview: serde_json::to_string_pretty(other).ok(),
                                pep723_requires_python: None,
                                pep723_dependencies: Vec::new(),
                                vault_secret_keys: Vec::new(),
                                bound_plugin_badges: Vec::new(),
                                params: BTreeMap::new(),
                                is_zero_token: true,
                            });
                        }
                    }
                }
            }
        }
    }

    // 3. Final Delivery card
    let delivery_sub = match delivery_mode {
        AutomationDeliveryMode::DesktopNotify => tr_str(
            lang,
            "完成时推送桌面通知（exit 10 或 notify:false 时静默）",
            "Push desktop notification on completion (silent on exit 10 or notify:false)",
        )
        .to_string(),
        AutomationDeliveryMode::TargetChat => match rec.target_chat_id {
            Some(cid) => format!(
                "{} #{cid}",
                tr_str(lang, "投递结果至会话", "Deliver result to chat")
            ),
            None => tr_str(lang, "投递结果至当前会话", "Deliver result to active chat").to_string(),
        },
        AutomationDeliveryMode::SilentRecord => tr_str(
            lang,
            "仅写入本地运行时间线，不打扰",
            "Record silently in run timeline only",
        )
        .to_string(),
    };
    linear_steps.push(AutomationLinearStep {
        step_id: "step_delivery".to_string(),
        kind_badge: tr_str(lang, "结果投递", "Delivery").to_string(),
        title: delivery_mode.label(lang).to_string(),
        subtitle: delivery_sub,
        code_preview: None,
        pep723_requires_python: None,
        pep723_dependencies: Vec::new(),
        vault_secret_keys: Vec::new(),
        bound_plugin_badges: Vec::new(),
        params: BTreeMap::new(),
        is_zero_token: true,
    });

    // 4. Run timeline
    let mut timeline: Vec<AutomationRunTimelineItem> = wf_runs
        .into_iter()
        .take(20)
        .map(|run| build_timeline_item(run, lang))
        .collect();
    timeline.sort_by(|a, b| b.started_at_ms.cmp(&a.started_at_ms));

    let latest = timeline.first();
    let last_badge = latest
        .map(|r| r.badge)
        .unwrap_or_else(|| AutomationRunBadge::from_status(rec.last_run_status));
    let last_duration_ms = latest.and_then(|r| r.duration_ms);
    let last_tokens = latest.map(|r| r.llm_tokens_used);
    let last_summary = latest.map(|r| r.summary_text.clone());
    let has_pending_takeover = matches!(
        last_badge,
        AutomationRunBadge::PausedTakeover | AutomationRunBadge::PausedApproval
    );

    AutomationEntry {
        workflow_id: rec.workflow_id,
        name: rec.name,
        description: rec.description,
        mode: rec.mode,
        is_zero_token,
        source_plugin_app_id: rec.source_plugin_app_id,
        source_plugin_automation_id: rec.source_plugin_automation_id,
        has_plugin_ui: rec.has_plugin_ui,
        bound_plugin_app_ids: bound_plugin_set.into_iter().collect(),
        enabled: rec.enabled,
        schedule: rec.schedule,
        schedule_preset,
        schedule_cron,
        timezone,
        wake_catch_up,
        schedule_human,
        next_run_label,
        delivery_mode,
        deliver_to_chat: rec.deliver_to_chat,
        target_chat_id: rec.target_chat_id,
        ai_prompt,
        ai_model,
        script_interpreter,
        script_code,
        pep723_requires_python,
        pep723_dependencies,
        vault_secret_keys,
        input_params,
        linear_steps,
        last_badge,
        last_duration_ms,
        last_tokens,
        last_summary,
        has_pending_takeover,
        runs: timeline,
        workflow: rec.workflow,
    }
}

fn build_timeline_item(run: WorkflowRunState, lang: &str) -> AutomationRunTimelineItem {
    let badge = AutomationRunBadge::from_status(Some(run.status));
    let duration_ms = run
        .finished_at_ms
        .map(|end| end.saturating_sub(run.started_at_ms).max(0) as u64);
    let full_output = extract_full_run_output(&run, lang);
    let summary_text = full_output
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().chars().take(240).collect::<String>())
        .unwrap_or_else(|| badge.label(lang).to_string());
    let (pending_takeover_reason, pending_takeover_url) = match &run.pending_takeover {
        Some(t) => (Some(t.reason.clone()), t.page_url.clone()),
        None => (None, None),
    };
    AutomationRunTimelineItem {
        run_id: run.run_id,
        badge,
        status_raw: run.status.as_str().to_string(),
        dry_run: run.dry_run,
        trigger_source: run.trigger_source,
        started_at_ms: run.started_at_ms,
        finished_at_ms: run.finished_at_ms,
        duration_ms,
        llm_tokens_used: run.llm_tokens_used,
        summary_text,
        full_output,
        pending_takeover_reason,
        pending_takeover_url,
        pending_approval_reason: run.pending_approval_reason,
        self_heal_proposal: run.self_heal_proposal,
        traces: run.traces,
    }
}

/// Builds a complete, never-over-truncated output block for a run timeline entry.
pub fn extract_full_run_output(run: &WorkflowRunState, lang: &str) -> String {
    if let Some(ref cp) = run.pending_takeover {
        let mut msg = format!(
            "{}: {}",
            tr_str(lang, "待人工接管", "Needs Human Takeover"),
            cp.reason
        );
        if let Some(ref url) = cp.page_url {
            if !url.trim().is_empty() {
                msg.push_str(&format!("\nURL: {url}"));
            }
        }
        return msg;
    }
    if let Some(ref reason) = run.pending_approval_reason {
        return format!("{}: {reason}", tr_str(lang, "待人工审批", "Needs Approval"));
    }
    if let Some(ref err) = run.last_error {
        return err.clone();
    }
    let mut sections: Vec<String> = Vec::new();
    for trace in &run.traces {
        if trace.node_kind == "trigger" {
            continue;
        }
        if let Some(ref out) = trace.output {
            if let Some(txt) = extract_readable_value(out) {
                sections.push(txt);
                continue;
            }
        }
        if let Some(ref stdout) = trace.stdout_preview {
            let t = stdout.trim();
            if !t.is_empty() {
                sections.push(t.to_string());
            }
        }
    }
    if !sections.is_empty() {
        return sections.join("\n\n");
    }
    for (nid, val) in &run.step_outputs {
        if nid == "trigger" {
            continue;
        }
        if let Some(txt) = extract_readable_value(val) {
            sections.push(txt);
        }
    }
    if !sections.is_empty() {
        return sections.join("\n\n");
    }
    AutomationRunBadge::from_status(Some(run.status))
        .label(lang)
        .to_string()
}

fn extract_readable_value(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Value::Object(map) => {
            for key in [
                "markdown",
                "response_text",
                "response",
                "text",
                "answer",
                "summary",
                "message",
                "stdout",
            ] {
                if let Some(Value::String(s)) = map.get(key) {
                    let t = s.trim();
                    if !t.is_empty() {
                        return Some(t.to_string());
                    }
                }
            }
            for nested in ["script", "browser", "computer", "wasm", "result", "outputs"] {
                if let Some(v) = map.get(nested) {
                    if let Some(found) = extract_readable_value(v) {
                        return Some(found);
                    }
                }
            }
            serde_json::to_string_pretty(val)
                .ok()
                .filter(|s| s != "{}")
        }
        other => serde_json::to_string_pretty(other).ok(),
    }
}

/// Builds a JSON input payload object for running an automation with optional script parameters.
pub fn build_run_inputs_json(params: &BTreeMap<String, String>) -> Value {
    if params.is_empty() {
        Value::Null
    } else {
        json!({ "params": params })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::app_shell::fabushi_local_harness::FabushiLocalHarness;

    #[test]
    fn pep723_and_vault_secret_extractors_surface_metadata_without_plaintext() {
        let src = r#"# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "httpx>=0.27",
#   "pydantic>=2.0",
# ]
# ///
import os
key = "{{secrets.STRIPE_API_KEY}}"
other = os.environ["FABUSHI_SECRET_WEBHOOK_TOKEN"]
"#;
        let (req_py, deps) = parse_pep723_header_preview(src);
        assert_eq!(req_py.as_deref(), Some(">=3.11"));
        assert_eq!(deps, vec!["httpx>=0.27".to_string(), "pydantic>=2.0".to_string()]);

        let wf = DurableWorkflow::inline_script(
            "wf_sec".to_string(),
            "Vault Test".to_string(),
            "schedule",
            "python3".to_string(),
            src.to_string(),
            Vec::new(),
            BTreeMap::new(),
            Some(30),
        );
        let secrets = extract_vault_secret_keys(&wf);
        assert!(secrets.contains(&"STRIPE_API_KEY".to_string()));
        assert!(secrets.contains(&"FABUSHI_SECRET_WEBHOOK_TOKEN".to_string()));
    }

    #[test]
    fn human_schedule_formats_daily_weekly_monthly_and_wake_catch_up() {
        let daily = ScheduleSpec::Cron {
            expression: "0 8 * * *".to_string(),
            timezone: Some("Asia/Shanghai".to_string()),
        };
        let (preset, cron, tz, human) = format_human_schedule(
            Some(&daily),
            &MisfirePolicy::RunOnceOnWake {
                misfire_grace_secs: None,
            },
            "zh-CN",
        );
        assert_eq!(preset, AutomationSchedulePreset::Daily);
        assert_eq!(cron, "0 8 * * *");
        assert_eq!(tz, "Asia/Shanghai");
        assert_eq!(human, "每天 08:00 · 唤醒补跑");

        let monthly = ScheduleSpec::Cron {
            expression: "30 9 1 * *".to_string(),
            timezone: Some("UTC".to_string()),
        };
        let (m_preset, _, _, m_human) =
            format_human_schedule(Some(&monthly), &MisfirePolicy::Skip, "en");
        assert_eq!(m_preset, AutomationSchedulePreset::Monthly);
        assert_eq!(m_human, "Monthly #1 09:30");
    }

    #[tokio::test]
    async fn automations_studio_crud_filter_and_run_flow_work_against_harness() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let harness = FabushiLocalHarness::open_ephemeral(tmp.path(), tmp.path(), None)
            .expect("open ephemeral harness");
        let svc = harness.workflow_service();

        let mut studio = AutomationsStudioState::new();
        studio.hydrate_from_service(&svc, "zh-CN");
        assert!(studio.items.is_empty());

        // 1. Create a 0-Token PEP 723 Python script automation via studio actions.
        studio.apply_action(
            AutomationStudioAction::OpenCreateModal {
                zero_token_script: true,
            },
            Some(&svc),
            "zh-CN",
        );
        studio.apply_action(
            AutomationStudioAction::ApplyCreateStarter("monthly_bill_check"),
            Some(&svc),
            "zh-CN",
        );
        let eff = studio.apply_action(AutomationStudioAction::SubmitCreate, Some(&svc), "zh-CN");
        assert!(matches!(eff, AutomationHostEffect::ChangedAndToast(_)));
        assert_eq!(studio.items.len(), 1);
        let created_id = studio.items[0].workflow_id.clone();
        assert!(studio.items[0].is_zero_token);
        assert_eq!(
            studio.items[0].pep723_requires_python.as_deref(),
            Some(">=3.11")
        );

        // 2. Create an AI task automation ("晨间简报") via starter.
        studio.apply_action(
            AutomationStudioAction::OpenCreateModal {
                zero_token_script: false,
            },
            Some(&svc),
            "zh-CN",
        );
        studio.apply_action(
            AutomationStudioAction::ApplyCreateStarter("morning_brief"),
            Some(&svc),
            "zh-CN",
        );
        studio.apply_action(AutomationStudioAction::SubmitCreate, Some(&svc), "zh-CN");
        assert_eq!(studio.items.len(), 2);

        // 3. Verify filter tabs split 0-Token vs AI Tasks cleanly.
        studio.apply_action(
            AutomationStudioAction::SetFilter(AutomationFilterTab::ZeroToken),
            Some(&svc),
            "zh-CN",
        );
        assert_eq!(studio.filtered_items().len(), 1);
        studio.apply_action(
            AutomationStudioAction::SetFilter(AutomationFilterTab::AiTasks),
            Some(&svc),
            "zh-CN",
        );
        assert_eq!(studio.filtered_items().len(), 1);

        // 4. Toggle pause/resume and delete.
        studio.apply_action(
            AutomationStudioAction::ToggleEnabled {
                workflow_id: created_id.clone(),
                enabled: false,
            },
            Some(&svc),
            "zh-CN",
        );
        assert!(
            !studio
                .items
                .iter()
                .find(|i| i.workflow_id == created_id)
                .unwrap()
                .enabled
        );
        studio.apply_action(
            AutomationStudioAction::DeleteAutomation(created_id),
            Some(&svc),
            "zh-CN",
        );
        assert_eq!(studio.items.len(), 1);
    }
}
