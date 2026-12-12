//! Unified Fabushi Usage, Library & Workspace shell view.
//!
//! Replaces the legacy 2,912-line parallel OpenBot workspace shell with a focused GPUI host
//! for Usage/Credits telemetry, Machine/Storage metrics, and unified Fabushi workspace routing.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use crate::views::app_shell::bot_fusion_runtime::{
    FabushiBotFusionRuntime, WorkflowSaveRequest,
};
use crate::views::app_shell::fabushi_local_harness::FABUSHI_STATE_DB_FILE;
use crate::views::app_shell::workflow_executors::{
    HarnessRoutineStepExecutor, HarnessWorkflowStepExecutor, durable_workflow_to_canvas_graph,
    sync_studio_workflow_to_harness,
};
use fabushi_harness::storage::FabushiStateDb;
use fabushi_harness::workflows::{
    ExecutionSurface, FabushiWorkflowService, SafeWorkflowHttpClient, VaultWorkflowSecretResolver,
};
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::theme::TdesktopThemePalette;
use crate::theme::openbot_palette::{OpenBotColorScheme, OpenBotPalette};

use super::automations_studio::{
    AutomationHostEffect, AutomationInputTarget, AutomationStudioAction, AutomationsStudioState,
    build_run_inputs_json,
};
use super::automations_studio_view::render_automations_studio;
use super::secondary_pages::{
    CreditLedgerEntry, LibraryPanelState, UsageAndCreditsState, UsageAndCreditsUiAction,
    UsageOpenPopover, render_credits_wallet_interactive, render_library_panel,
    render_usage_and_credits_interactive_with_rings,
};
use super::shell_state::{OpenBotPage, OpenBotShellState, ServerPlatform, UsageRingMetric};
use super::workflow_canvas::{
    InstalledPluginPickerItem, WorkflowCanvasState, WorkflowStudioViewMode, WorkflowSubToolPanel,
    WorkflowTextInputTarget,
};
use super::workflow_interactive::{
    WorkflowUiAction, apply_workflow_ui_action, handle_canvas_pointer_down,
    handle_canvas_pointer_move, handle_canvas_pointer_up, handle_canvas_scroll_wheel,
    handle_node_pointer_down, hydrate_workflows_from_runtime, render_workflow_canvas_interactive,
    render_workflow_view_mode_switcher,
};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ActiveOpenBotTarget {
    #[default]
    None,
    Agent(String),
    Channel(String),
}

#[derive(Debug, Clone, Default)]
pub struct WorkspaceAgentEntry {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub enum OpenBotWorkspaceEvent {
    UsageAction(UsageAndCreditsUiAction),
    OpenProvidersSettings,
    OpenConnectProviderModal { initial_provider_id: Option<String> },
    OpenBillingSettings,
    OpenSettingsRouter,
    /// Launches an installed `.zip` plugin's UI tab (`has_plugin_ui == true`).
    OpenPluginApp { app_id: String },
    /// Opens Desktop's native `.zip`/`.tar.gz` plugin archive import & preflight dialog.
    ImportPluginArchive,
    /// Packages and installs an automation as a local 0-Token `.zip` plugin package.
    DistillAutomationToPluginZip { workflow_id: String },
    /// Exports an automation as a deterministic standard `.zip` plugin package file.
    ExportAutomationPluginZip { workflow_id: String },
    /// Notifies `AppShell` to refresh Global Tasks Cron sync and ensure background scheduler is active.
    AutomationsChanged,
    /// Surfaces a non-chat status toast in `AppShell`.
    ShowToast { message: String, duration_ms: u64 },
}

impl EventEmitter<OpenBotWorkspaceEvent> for OpenBotWorkspaceShell {}

pub struct OpenBotWorkspaceShell {
    pub data_dir: PathBuf,
    pub embedded_in_app_shell: bool,
    pub platform: ServerPlatform,
    pub palette: OpenBotPalette,
    pub lang_id: String,
    pub active_page: OpenBotPage,
    pub active_target: ActiveOpenBotTarget,
    pub shell: OpenBotShellState,
    pub usage_rings: Vec<UsageRingMetric>,
    pub usage_credits: UsageAndCreditsState,
    pub library_panel: LibraryPanelState,
    pub automations_studio: AutomationsStudioState,
    pub workflow_canvas: WorkflowCanvasState,
    pub agents: Vec<WorkspaceAgentEntry>,
    pub window_width_px: u32,
    pub active_input_draft: String,
    workflow_runtime: Option<Arc<FabushiBotFusionRuntime>>,
    preferred_workflow_service: Option<Arc<FabushiWorkflowService>>,
    preferred_tokio_handle: Option<tokio::runtime::Handle>,
}

impl Default for OpenBotWorkspaceShell {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenBotWorkspaceShell {
    pub fn new() -> Self {
        Self::with_data_dir(std::env::temp_dir().join("fabushi-workspace"))
    }

    pub fn with_data_dir(data_dir: impl AsRef<Path>) -> Self {
        let platform = if cfg!(target_os = "macos") {
            ServerPlatform::MacOs
        } else if cfg!(target_os = "windows") {
            ServerPlatform::Windows
        } else {
            ServerPlatform::Linux
        };
        Self {
            data_dir: data_dir.as_ref().to_path_buf(),
            embedded_in_app_shell: false,
            platform,
            palette: OpenBotPalette::dark(),
            lang_id: "en".to_string(),
            active_page: OpenBotPage::Usage,
            active_target: ActiveOpenBotTarget::None,
            shell: OpenBotShellState::default(),
            usage_rings: Vec::new(),
            usage_credits: UsageAndCreditsState::default(),
            library_panel: LibraryPanelState::default(),
            automations_studio: AutomationsStudioState::new(),
            workflow_canvas: WorkflowCanvasState::empty_workspace(),
            agents: Vec::new(),
            window_width_px: 1200,
            active_input_draft: String::new(),
            workflow_runtime: None,
            preferred_workflow_service: None,
            preferred_tokio_handle: None,
        }
    }

    pub fn set_embedded_in_app_shell(&mut self, embedded: bool) {
        self.embedded_in_app_shell = embedded;
    }

    pub fn sync_color_scheme(&mut self, scheme: OpenBotColorScheme) {
        self.palette = OpenBotPalette::for_scheme(scheme);
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        let scheme = if palette.mode.is_dark() {
            OpenBotColorScheme::Dark
        } else {
            OpenBotColorScheme::Light
        };
        self.sync_color_scheme(scheme);
    }

    pub fn sync_locale(&mut self, lang_id: &str) {
        self.lang_id = lang_id.to_string();
    }

    pub fn set_language(&mut self, lang_id: &str) {
        self.sync_locale(lang_id);
    }

    pub fn set_window_width(&mut self, width_px: u32) {
        self.window_width_px = width_px.max(320);
    }

    pub fn set_workflow_runtime(&mut self, runtime: Arc<FabushiBotFusionRuntime>) {
        if let Some(svc) = runtime.workflow_service() {
            self.preferred_workflow_service = Some(Arc::clone(svc));
        }
        self.workflow_runtime = Some(runtime);
    }

    /// Binds Desktop's canonical harness [`FabushiWorkflowService`] and Tokio handle so Workflows
    /// Studio reuses the live AI/Browser/Computer/Scheduler runtime instead of creating a duplicate.
    pub fn set_workflow_service(
        &mut self,
        service: Arc<FabushiWorkflowService>,
        tokio_handle: tokio::runtime::Handle,
    ) {
        self.preferred_workflow_service = Some(Arc::clone(&service));
        self.preferred_tokio_handle = Some(tokio_handle.clone());
        if let Some(ref existing_rt) = self.workflow_runtime {
            let already_bound = existing_rt
                .workflow_service()
                .is_some_and(|cur| Arc::ptr_eq(cur, &service));
            if !already_bound {
                let upgraded = existing_rt
                    .with_workflow_service(Arc::clone(&service))
                    .with_workflow_executor(Arc::new(HarnessWorkflowStepExecutor::new(
                        Arc::clone(&service),
                        tokio_handle.clone(),
                    )))
                    .with_routine_executor(Arc::new(HarnessRoutineStepExecutor::new(
                        service,
                        tokio_handle,
                    )));
                self.workflow_runtime = Some(upgraded);
            }
        }
    }

    fn standalone_workflow_tokio_handle() -> Option<tokio::runtime::Handle> {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
                return Some(handle);
            }
        }
        static STANDALONE_WORKFLOW_TOKIO_RT: OnceLock<Option<tokio::runtime::Runtime>> =
            OnceLock::new();
        STANDALONE_WORKFLOW_TOKIO_RT
            .get_or_init(|| {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .thread_name("fabushi-ws-wf")
                    .enable_all()
                    .build()
                    .ok()
            })
            .as_ref()
            .map(tokio::runtime::Runtime::handle)
            .cloned()
    }

    pub fn ensure_workflow_runtime(&mut self) -> Option<Arc<FabushiBotFusionRuntime>> {
        if let Some(ref rt) = self.workflow_runtime {
            if let Some(ref preferred_svc) = self.preferred_workflow_service {
                let already_bound = rt
                    .workflow_service()
                    .is_some_and(|cur| Arc::ptr_eq(cur, preferred_svc));
                if !already_bound {
                    if let Some(rt_handle) = self
                        .preferred_tokio_handle
                        .clone()
                        .or_else(Self::standalone_workflow_tokio_handle)
                    {
                        let upgraded = rt
                            .with_workflow_service(Arc::clone(preferred_svc))
                            .with_workflow_executor(Arc::new(HarnessWorkflowStepExecutor::new(
                                Arc::clone(preferred_svc),
                                rt_handle.clone(),
                            )))
                            .with_routine_executor(Arc::new(HarnessRoutineStepExecutor::new(
                                Arc::clone(preferred_svc),
                                rt_handle,
                            )));
                        self.workflow_runtime = Some(Arc::clone(&upgraded));
                        return Some(upgraded);
                    }
                }
            }
            return Some(Arc::clone(rt));
        }
        if let Ok(rt) = FabushiBotFusionRuntime::open(&self.data_dir) {
            let rt_handle = self
                .preferred_tokio_handle
                .clone()
                .or_else(Self::standalone_workflow_tokio_handle);
            let rt = match (self.preferred_workflow_service.clone(), rt_handle) {
                (Some(wf_service), Some(handle)) => rt
                    .with_workflow_service(Arc::clone(&wf_service))
                    .with_workflow_executor(Arc::new(HarnessWorkflowStepExecutor::new(
                        Arc::clone(&wf_service),
                        handle.clone(),
                    )))
                    .with_routine_executor(Arc::new(HarnessRoutineStepExecutor::new(
                        wf_service,
                        handle,
                    ))),
                (None, Some(handle)) => {
                    let db_path = self.data_dir.join(FABUSHI_STATE_DB_FILE);
                    let workflows_root = self.data_dir.join("workflows");
                    match FabushiStateDb::open_with_recovery(db_path) {
                        Ok((state_db, _recovery)) => {
                            let mut svc =
                                FabushiWorkflowService::new(Arc::new(state_db), workflows_root)
                                    .with_default_surface(ExecutionSurface::Desktop)
                                    .with_secret_resolver(Arc::new(
                                        VaultWorkflowSecretResolver::open_default_os_keyring(),
                                    ));
                            if let Ok(http) = SafeWorkflowHttpClient::default_client() {
                                svc = svc.with_http_client(Arc::new(http));
                            }
                            let wf_service = Arc::new(svc);
                            rt.with_workflow_service(Arc::clone(&wf_service))
                                .with_workflow_executor(Arc::new(HarnessWorkflowStepExecutor::new(
                                    Arc::clone(&wf_service),
                                    handle.clone(),
                                )))
                                .with_routine_executor(Arc::new(HarnessRoutineStepExecutor::new(
                                    wf_service,
                                    handle,
                                )))
                        }
                        Err(_) => rt,
                    }
                }
                _ => rt,
            };
            self.workflow_runtime = Some(Arc::clone(&rt));
            return Some(rt);
        }
        None
    }

    pub fn sync_workflow_agents(&mut self, live_agents: Vec<(String, String)>) {
        let mut merged: Vec<(String, String)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (id, name) in live_agents {
            if !id.is_empty() && seen.insert(id.clone()) {
                merged.push((id, name));
            }
        }
        if let Some(rt) = self.workflow_runtime.as_ref() {
            for agent in rt.agents().list_agents() {
                if !agent.id.is_empty() && seen.insert(agent.id.clone()) {
                    merged.push((agent.id, agent.name));
                }
            }
        }
        self.agents = merged
            .iter()
            .map(|(id, name)| WorkspaceAgentEntry {
                id: id.clone(),
                name: name.clone(),
            })
            .collect();
        self.workflow_canvas.available_agents = merged;
    }

    pub fn sync_installed_plugins(&mut self, plugins: Vec<InstalledPluginPickerItem>) {
        self.workflow_canvas.available_plugins = plugins.clone();
        self.automations_studio.available_plugins = plugins;
    }

    pub fn workflow_view_mode(&self) -> WorkflowStudioViewMode {
        self.workflow_canvas.view_mode
    }

    /// Switches seamlessly between `画布编排` (`Canvas`) and `列表与历史` (`Automations`),
    /// synchronizing live state and preserving the user's selected workflow across both views.
    pub fn set_workflow_view_mode(&mut self, mode: WorkflowStudioViewMode) {
        if self.workflow_canvas.view_mode == mode {
            return;
        }
        self.workflow_canvas.close_transient_menus();
        self.workflow_canvas.active_text_input = WorkflowTextInputTarget::None;
        self.automations_studio.active_input = AutomationInputTarget::None;
        let lang = self.lang_id.clone();

        match mode {
            WorkflowStudioViewMode::Automations => {
                self.workflow_canvas.view_mode = WorkflowStudioViewMode::Automations;
                let active_canvas_id = self
                    .workflow_canvas
                    .has_active_workflow
                    .then(|| self.workflow_canvas.workflow_id.clone())
                    .filter(|id| !id.trim().is_empty());
                let active_title = self.workflow_canvas.title.clone();
                let active_graph = self.workflow_canvas.graph.clone();
                let active_paused = self.workflow_canvas.paused;

                if let Some((svc, _)) = self.resolve_workflow_service_and_handle() {
                    if let Some(ref cid) = active_canvas_id {
                        let _ = sync_studio_workflow_to_harness(
                            &svc,
                            cid,
                            &active_title,
                            &active_graph,
                            active_paused,
                        );
                    }
                    self.automations_studio.hydrate_from_service(&svc, &lang);
                    if let Some(ref cid) = active_canvas_id {
                        let studio_prefixed = format!("studio_{cid}");
                        if let Some(found) = self.automations_studio.items.iter().find(|it| {
                            it.workflow_id == *cid || it.workflow_id == studio_prefixed
                        }) {
                            self.automations_studio.selected_id = Some(found.workflow_id.clone());
                            self.automations_studio.sync_detail_draft_from_selected(true);
                        }
                    }
                }
            }
            WorkflowStudioViewMode::Canvas => {
                self.workflow_canvas.view_mode = WorkflowStudioViewMode::Canvas;
                if let Some(selected_wf_id) = self.automations_studio.selected_id.clone() {
                    self.open_automation_in_canvas(&selected_wf_id);
                } else if !self.workflow_canvas.hydrated_from_store {
                    self.hydrate_workflows_live();
                }
            }
        }
    }

    /// Focuses or materializes a Layer-1 automation (`workflow_id`) directly onto the interactive
    /// Workflow Canvas and flips into `WorkflowStudioViewMode::Canvas`.
    pub fn open_automation_in_canvas(&mut self, workflow_id: &str) {
        let trimmed = workflow_id.trim();
        self.workflow_canvas.view_mode = WorkflowStudioViewMode::Canvas;
        self.workflow_canvas.close_transient_menus();
        self.automations_studio.active_input = AutomationInputTarget::None;
        if trimmed.is_empty() {
            return;
        }
        let lang = self.lang_id.clone();
        let data_dir = self.data_dir.clone();
        let svc_opt = self.resolve_workflow_service_and_handle().map(|(s, _)| s);
        let Some(rt) = self.ensure_workflow_runtime() else {
            return;
        };

        // 1. Prefer an existing native Canvas workflow (direct match or `studio_<canvas_id>`).
        let stripped = trimmed.strip_prefix("studio_").unwrap_or(trimmed);
        let existing_canvas_id = if matches!(rt.workflows().get_workflow(stripped), Ok(Some(_))) {
            Some(stripped.to_string())
        } else if matches!(rt.workflows().get_workflow(trimmed), Ok(Some(_))) {
            Some(trimmed.to_string())
        } else {
            None
        };

        let target_canvas_id = if let Some(cid) = existing_canvas_id {
            cid
        } else if let Some(rec) = svc_opt
            .as_deref()
            .and_then(|s| s.get_workflow(trimmed).ok().flatten())
        {
            let projected_graph = durable_workflow_to_canvas_graph(&rec);
            match rt.workflows().save_workflow(WorkflowSaveRequest {
                workflow_id: Some(rec.workflow_id.clone()),
                title: rec.name.clone(),
                graph: projected_graph,
                raw_json_bytes: None,
                allow_loops: true,
                base_revision: None,
            }) {
                Ok(saved) => saved.workflow_id,
                Err(_) => return,
            }
        } else {
            return;
        };

        hydrate_workflows_from_runtime(&mut self.workflow_canvas, &rt, &data_dir);
        apply_workflow_ui_action(
            &mut self.workflow_canvas,
            WorkflowUiAction::SelectWorkflow(target_canvas_id),
            Some(rt.as_ref()),
            Some(data_dir.as_path()),
            &lang,
        );
        self.workflow_canvas.view_mode = WorkflowStudioViewMode::Canvas;
    }

    pub fn resolve_workflow_service_and_handle(
        &mut self,
    ) -> Option<(Arc<FabushiWorkflowService>, tokio::runtime::Handle)> {
        let handle = self
            .preferred_tokio_handle
            .clone()
            .or_else(Self::standalone_workflow_tokio_handle)?;
        if let Some(ref svc) = self.preferred_workflow_service {
            return Some((Arc::clone(svc), handle));
        }
        let rt = self.ensure_workflow_runtime()?;
        let svc = rt.workflow_service()?.clone();
        Some((svc, handle))
    }

    pub fn hydrate_workflows_live(&mut self) {
        let lang = self.lang_id.clone();
        if let Some((svc, _)) = self.resolve_workflow_service_and_handle() {
            self.automations_studio.hydrate_from_service(&svc, &lang);
        }
        let prev_id = self.workflow_canvas.workflow_id.clone();
        let was_hydrated = self.workflow_canvas.hydrated_from_store;
        let preserved_mode = self.workflow_canvas.view_mode;
        let preserved_plugins = self.workflow_canvas.available_plugins.clone();
        if let Some(rt) = self.ensure_workflow_runtime() {
            hydrate_workflows_from_runtime(&mut self.workflow_canvas, &rt, &self.data_dir);
            if self.workflow_canvas.has_active_workflow
                && !self.workflow_canvas.graph.nodes.is_empty()
                && (!was_hydrated || self.workflow_canvas.workflow_id != prev_id)
            {
                self.workflow_canvas.fit_to_view(960.0, 560.0);
            }
        } else if !self.workflow_canvas.hydrated_from_store {
            self.workflow_canvas = WorkflowCanvasState::empty_workspace();
            self.workflow_canvas.hydrated_from_store = true;
            self.workflow_canvas.view_mode = preserved_mode;
            self.workflow_canvas.available_plugins = preserved_plugins;
        }
    }

    pub fn sync_wallet_credits(
        &mut self,
        stars_balance: i64,
        ton_balance: f64,
        pending_stars: i64,
        ledger: Vec<CreditLedgerEntry>,
    ) {
        self.usage_credits
            .apply_wallet(stars_balance, ton_balance, pending_stars, ledger);
    }

    pub fn select_page(&mut self, page: OpenBotPage) {
        self.active_page = page;
        self.shell.page_rail.active_page = page;
    }

    pub fn open_workflows_page(&mut self) {
        self.select_page(OpenBotPage::Workflows);
        self.hydrate_workflows_live();
    }

    /// Opens the unified Automations Studio (`列表与历史`) view and optionally focuses a specific workflow ID.
    pub fn open_automations_studio(&mut self, select_workflow_id: Option<&str>) {
        self.workflow_canvas.view_mode = WorkflowStudioViewMode::Automations;
        self.open_workflows_page();
        if let Some(wf_id) = select_workflow_id {
            let trimmed = wf_id.trim();
            if !trimmed.is_empty() {
                self.automations_studio.create_draft.open = false;
                self.automations_studio.selected_id = Some(trimmed.to_string());
                self.automations_studio.sync_detail_draft_from_selected(true);
            }
        }
    }

    /// Executes an interactive Workflows Studio action, honoring the active Dual-View mode
    /// (`画布编排` ↔ `列表与历史`) and keeping Canvas + Automations Studio synchronized.
    pub fn dispatch_workflow_action(&mut self, action: WorkflowUiAction) {
        if let WorkflowUiAction::SetViewMode(mode) = action {
            self.set_workflow_view_mode(mode);
            return;
        }
        if self.workflow_canvas.view_mode == WorkflowStudioViewMode::Automations
            && matches!(action, WorkflowUiAction::CreateNewWorkflow)
        {
            let lang = self.lang_id.clone();
            let _ = self.automations_studio.apply_action(
                AutomationStudioAction::OpenCreateModal {
                    zero_token_script: false,
                },
                None,
                &lang,
            );
            return;
        }
        let should_refresh_automations = matches!(
            action,
            WorkflowUiAction::RunWorkflow { .. }
                | WorkflowUiAction::DryRunWorkflow { .. }
                | WorkflowUiAction::DeleteCurrentWorkflow
                | WorkflowUiAction::TogglePaused
                | WorkflowUiAction::SetNodePlugin { .. }
                | WorkflowUiAction::SetRunNodeMode { .. }
                | WorkflowUiAction::SetTriggerScheduleConfig { .. }
        );
        let rt = self.ensure_workflow_runtime();
        let lang = self.lang_id.clone();
        let data_dir = self.data_dir.clone();
        apply_workflow_ui_action(
            &mut self.workflow_canvas,
            action,
            rt.as_deref(),
            Some(data_dir.as_path()),
            &lang,
        );
        if should_refresh_automations {
            if let Some((svc, _)) = self.resolve_workflow_service_and_handle() {
                self.automations_studio.hydrate_from_service(&svc, &lang);
            }
        }
    }

    pub fn workflow_active_input_text(&self) -> &str {
        if self.workflow_canvas.view_mode == WorkflowStudioViewMode::Automations
            && self.automations_studio.has_active_text_input()
        {
            return self.automations_studio.active_input_text();
        }
        match self.workflow_canvas.active_text_input {
            WorkflowTextInputTarget::None => {
                if self.automations_studio.has_active_text_input() {
                    self.automations_studio.active_input_text()
                } else {
                    ""
                }
            }
            WorkflowTextInputTarget::SearchNodes => &self.workflow_canvas.search_query,
            WorkflowTextInputTarget::SearchAddMenu => &self.workflow_canvas.add_menu_query,
            _ => &self.workflow_canvas.input_buffer,
        }
    }

    pub fn active_input_text(&self) -> &str {
        if self.active_page == OpenBotPage::Workflows {
            return self.workflow_active_input_text();
        }
        &self.active_input_draft
    }

    pub fn clear_active_input(&mut self) {
        if self.active_page == OpenBotPage::Workflows {
            if self.workflow_canvas.view_mode == WorkflowStudioViewMode::Automations
                && self.automations_studio.has_active_text_input()
            {
                self.automations_studio.clear_active_input();
                return;
            }
            match self.workflow_canvas.active_text_input {
                WorkflowTextInputTarget::None => {
                    if self.automations_studio.has_active_text_input() {
                        self.automations_studio.clear_active_input();
                    }
                }
                WorkflowTextInputTarget::SearchNodes => self.workflow_canvas.search_query.clear(),
                WorkflowTextInputTarget::SearchAddMenu => {
                    self.workflow_canvas.add_menu_query.clear();
                }
                _ => {
                    self.workflow_canvas.input_buffer.clear();
                    self.workflow_canvas.import_error = None;
                }
            }
            return;
        }
        self.active_input_draft.clear();
    }

    pub fn handle_text_input(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.active_page == OpenBotPage::Workflows {
            if self.workflow_canvas.view_mode == WorkflowStudioViewMode::Automations
                && self.automations_studio.push_text(text)
            {
                return;
            }
            if self.workflow_canvas.has_active_text_input() {
                if self.workflow_canvas.active_text_input == WorkflowTextInputTarget::SearchNodes {
                    self.workflow_canvas.search_query.push_str(text);
                } else if self.workflow_canvas.active_text_input
                    == WorkflowTextInputTarget::SearchAddMenu
                {
                    self.workflow_canvas.add_menu_query.push_str(text);
                } else {
                    self.workflow_canvas.input_buffer.push_str(text);
                    self.workflow_canvas.import_error = None;
                }
                return;
            }
            if self.workflow_canvas.view_mode == WorkflowStudioViewMode::Canvas
                && self.workflow_canvas.has_active_workflow
                && !self.workflow_canvas.import_dialog_open
                && text.chars().count() == 1
            {
                match text {
                    "+" | "=" => {
                        self.dispatch_workflow_action(WorkflowUiAction::ZoomIn);
                        return;
                    }
                    "-" => {
                        self.dispatch_workflow_action(WorkflowUiAction::ZoomOut);
                        return;
                    }
                    "!" => {
                        self.dispatch_workflow_action(WorkflowUiAction::FitToView);
                        return;
                    }
                    "T" => {
                        self.dispatch_workflow_action(WorkflowUiAction::TidyLayout);
                        return;
                    }
                    _ => {}
                }
            }
            let _ = self.automations_studio.push_text(text);
            return;
        }
        self.active_input_draft.push_str(text);
    }

    pub fn handle_backspace(&mut self) {
        if self.active_page == OpenBotPage::Workflows {
            if self.workflow_canvas.view_mode == WorkflowStudioViewMode::Automations
                && self.automations_studio.backspace()
            {
                return;
            }
            if self.workflow_canvas.has_active_text_input() {
                if self.workflow_canvas.active_text_input == WorkflowTextInputTarget::SearchNodes {
                    self.workflow_canvas.search_query.pop();
                } else if self.workflow_canvas.active_text_input
                    == WorkflowTextInputTarget::SearchAddMenu
                {
                    self.workflow_canvas.add_menu_query.pop();
                } else {
                    self.workflow_canvas.input_buffer.pop();
                    self.workflow_canvas.import_error = None;
                }
                return;
            }
            let _ = self.automations_studio.backspace();
            return;
        }
        self.active_input_draft.pop();
    }

    pub fn handle_delete(&mut self) {
        if self.active_page == OpenBotPage::Workflows {
            if self.workflow_canvas.view_mode == WorkflowStudioViewMode::Automations {
                if self.automations_studio.has_active_text_input() {
                    self.automations_studio.backspace();
                }
                return;
            }
            if self.workflow_canvas.has_active_text_input() {
                self.handle_backspace();
            } else if !self.workflow_canvas.selected_node_ids.is_empty() {
                self.dispatch_workflow_action(WorkflowUiAction::DeleteSelected);
            }
            return;
        }
        self.active_input_draft.clear();
    }

    pub fn handle_enter(&mut self, submit_mod: bool) {
        if self.active_page == OpenBotPage::Workflows {
            if self.workflow_canvas.view_mode == WorkflowStudioViewMode::Automations
                && self.automations_studio.has_active_text_input()
            {
                if self.automations_studio.is_multiline_input() && !submit_mod {
                    self.automations_studio.push_text("\n");
                    return;
                }
                let lang = self.lang_id.clone();
                let svc = self
                    .resolve_workflow_service_and_handle()
                    .map(|(s, _)| s);
                if self.automations_studio.create_draft.open {
                    let _ = self.automations_studio.apply_action(
                        AutomationStudioAction::SubmitCreate,
                        svc.as_deref(),
                        &lang,
                    );
                } else if self.automations_studio.active_input != AutomationInputTarget::Search {
                    let _ = self.automations_studio.apply_action(
                        AutomationStudioAction::SaveDetailChanges,
                        svc.as_deref(),
                        &lang,
                    );
                }
                return;
            }
            if self.workflow_canvas.has_active_text_input() {
                if self.workflow_canvas.active_text_input == WorkflowTextInputTarget::ImportJson {
                    self.workflow_canvas.input_buffer.push('\n');
                } else {
                    self.dispatch_workflow_action(WorkflowUiAction::CommitTextInput);
                }
            }
        }
    }

    pub fn handle_tab(&mut self) {}

    pub fn handle_escape(&mut self) {
        if self.active_page == OpenBotPage::Workflows {
            if self.automations_studio.has_active_text_input() {
                self.automations_studio.active_input = AutomationInputTarget::None;
                return;
            }
            if self.automations_studio.create_draft.open {
                self.automations_studio.create_draft.open = false;
                return;
            }
            if self.workflow_canvas.has_active_text_input() {
                self.dispatch_workflow_action(WorkflowUiAction::CancelTextInput);
            } else if self.workflow_canvas.import_dialog_open {
                self.dispatch_workflow_action(WorkflowUiAction::CloseImportDialog);
            } else if self.workflow_canvas.search_open {
                self.dispatch_workflow_action(WorkflowUiAction::ToggleSearch);
            } else if self.workflow_canvas.connecting_from.is_some() {
                self.dispatch_workflow_action(WorkflowUiAction::CancelConnect);
            } else if self.workflow_canvas.switcher_open
                || self.workflow_canvas.add_menu_open
                || self.workflow_canvas.runs_menu_open
                || self.workflow_canvas.zoom_menu_open
                || self.workflow_canvas.open_node_picker.is_some()
                || self.workflow_canvas.tab_context_menu_id.is_some()
                || self.workflow_canvas.sub_tool_panel != WorkflowSubToolPanel::None
            {
                self.workflow_canvas.close_transient_menus();
                self.workflow_canvas.sub_tool_panel = WorkflowSubToolPanel::None;
            } else if self.workflow_canvas.preview_version_id.is_some() {
                self.dispatch_workflow_action(WorkflowUiAction::CloseVersionPreview);
            } else if !self.workflow_canvas.selected_node_ids.is_empty() {
                self.dispatch_workflow_action(WorkflowUiAction::ClearSelection);
            }
        }
    }

    pub fn handle_shortcut(&mut self, chord: &super::command_palette::ShortcutChord) -> bool {
        let primary_mod = if self.platform == ServerPlatform::MacOs {
            chord.meta && !chord.ctrl
        } else {
            chord.ctrl && !chord.meta
        };
        if self.active_page == OpenBotPage::Workflows && primary_mod && !chord.alt {
            if self.workflow_canvas.view_mode == WorkflowStudioViewMode::Canvas {
                if chord.code.eq_ignore_ascii_case("KeyZ") {
                    if chord.shift {
                        self.dispatch_workflow_action(WorkflowUiAction::Redo);
                    } else {
                        self.dispatch_workflow_action(WorkflowUiAction::Undo);
                    }
                    return true;
                }
                if !chord.shift && chord.code.eq_ignore_ascii_case("KeyY") {
                    self.dispatch_workflow_action(WorkflowUiAction::Redo);
                    return true;
                }
                if !chord.shift && chord.code.eq_ignore_ascii_case("KeyF") {
                    self.dispatch_workflow_action(WorkflowUiAction::ToggleSearch);
                    return true;
                }
                if !chord.shift && chord.code.eq_ignore_ascii_case("Equal") {
                    self.dispatch_workflow_action(WorkflowUiAction::ZoomIn);
                    return true;
                }
                if !chord.shift && chord.code.eq_ignore_ascii_case("Minus") {
                    self.dispatch_workflow_action(WorkflowUiAction::ZoomOut);
                    return true;
                }
                if !self.workflow_canvas.has_active_text_input() {
                    if !chord.shift && chord.code.eq_ignore_ascii_case("KeyA") {
                        self.dispatch_workflow_action(WorkflowUiAction::SelectAllNodes);
                        return true;
                    }
                    if !chord.shift && chord.code.eq_ignore_ascii_case("KeyC") {
                        self.dispatch_workflow_action(WorkflowUiAction::CopySelected);
                        return true;
                    }
                    if !chord.shift && chord.code.eq_ignore_ascii_case("KeyV") {
                        self.dispatch_workflow_action(WorkflowUiAction::PasteClipboard);
                        return true;
                    }
                    if !chord.shift && chord.code.eq_ignore_ascii_case("KeyD") {
                        self.dispatch_workflow_action(WorkflowUiAction::DuplicateSelected);
                        return true;
                    }
                    if chord.shift && chord.code.eq_ignore_ascii_case("KeyL") {
                        self.dispatch_workflow_action(WorkflowUiAction::ToggleLockSelected);
                        return true;
                    }
                    if !chord.shift && chord.code.eq_ignore_ascii_case("Slash") {
                        self.dispatch_workflow_action(WorkflowUiAction::ToggleHud);
                        return true;
                    }
                }
                return false;
            }
            if !chord.shift && chord.code.eq_ignore_ascii_case("KeyF") {
                self.automations_studio.active_input = AutomationInputTarget::Search;
                return true;
            }
            if !chord.shift && chord.code.eq_ignore_ascii_case("KeyN") {
                let lang = self.lang_id.clone();
                let _ = self.automations_studio.apply_action(
                    AutomationStudioAction::OpenCreateModal {
                        zero_token_script: false,
                    },
                    None,
                    &lang,
                );
                return true;
            }
            if !chord.shift && chord.code.eq_ignore_ascii_case("KeyS") {
                if self.automations_studio.detail_draft.dirty {
                    let lang = self.lang_id.clone();
                    let svc = self
                        .resolve_workflow_service_and_handle()
                        .map(|(s, _)| s);
                    let _ = self.automations_studio.apply_action(
                        AutomationStudioAction::SaveDetailChanges,
                        svc.as_deref(),
                        &lang,
                    );
                    return true;
                }
            }
        }
        false
    }

    fn apply_workflow_ui_action_cx(&mut self, action: WorkflowUiAction, cx: &mut Context<Self>) {
        self.dispatch_workflow_action(action);
        cx.notify();
    }

    fn workflow_canvas_pointer_down(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        handle_canvas_pointer_down(&mut self.workflow_canvas, x, y);
        cx.notify();
    }

    fn workflow_node_pointer_down(
        &mut self,
        node_id: String,
        additive: bool,
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    ) {
        handle_node_pointer_down(&mut self.workflow_canvas, &node_id, additive, x, y);
        cx.notify();
    }

    fn workflow_canvas_pointer_move(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        if handle_canvas_pointer_move(&mut self.workflow_canvas, x, y) {
            cx.notify();
        }
    }

    fn workflow_canvas_pointer_up(&mut self, cx: &mut Context<Self>) {
        let rt = self.ensure_workflow_runtime();
        let lang = self.lang_id.clone();
        if handle_canvas_pointer_up(&mut self.workflow_canvas, rt.as_deref(), &lang) {
            cx.notify();
        }
    }

    fn workflow_canvas_scroll_wheel(
        &mut self,
        dx: f32,
        dy: f32,
        is_zoom_gesture: bool,
        cx: &mut Context<Self>,
    ) {
        handle_canvas_scroll_wheel(&mut self.workflow_canvas, dx, dy, is_zoom_gesture);
        cx.notify();
    }

    fn on_automation_studio_action(
        &mut self,
        action: AutomationStudioAction,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang_id.clone();
        let svc_and_handle = self.resolve_workflow_service_and_handle();
        let svc_opt = svc_and_handle.as_ref().map(|(s, _)| Arc::clone(s));
        let effect = self
            .automations_studio
            .apply_action(action, svc_opt.as_deref(), &lang);

        match effect {
            AutomationHostEffect::None => {}
            AutomationHostEffect::OpenInCanvas(workflow_id) => {
                self.open_automation_in_canvas(&workflow_id);
            }
            AutomationHostEffect::ChangedAndToast(message) => {
                cx.emit(OpenBotWorkspaceEvent::AutomationsChanged);
                cx.emit(OpenBotWorkspaceEvent::ShowToast {
                    message,
                    duration_ms: 2_600,
                });
            }
            AutomationHostEffect::ImportPluginArchive => {
                cx.emit(OpenBotWorkspaceEvent::ImportPluginArchive);
            }
            AutomationHostEffect::OpenPluginUi(app_id) => {
                cx.emit(OpenBotWorkspaceEvent::OpenPluginApp { app_id });
            }
            AutomationHostEffect::DistillToPluginZip(workflow_id) => {
                cx.emit(OpenBotWorkspaceEvent::DistillAutomationToPluginZip { workflow_id });
            }
            AutomationHostEffect::ExportPluginZip(workflow_id) => {
                cx.emit(OpenBotWorkspaceEvent::ExportAutomationPluginZip { workflow_id });
            }
            AutomationHostEffect::RunWorkflow {
                workflow_id,
                dry_run,
                params,
            } => {
                if let Some((svc, rt_handle)) = svc_and_handle {
                    let inputs = build_run_inputs_json(&params);
                    let wf_id_bg = workflow_id.clone();
                    let svc_bg = Arc::clone(&svc);
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        let join_res = rt_handle
                            .spawn(async move {
                                svc_bg
                                    .run_workflow_now(&wf_id_bg, dry_run, inputs)
                                    .await
                                    .map_err(|e| e.to_string())
                            })
                            .await;
                        let run_res = match join_res {
                            Ok(inner) => inner,
                            Err(e) => Err(format!("Task join error: {e}")),
                        };
                        let _ = weak.update(app, |this, cx| {
                            let lang_now = this.lang_id.clone();
                            let msg = this.automations_studio.finish_async_run(
                                &svc,
                                &workflow_id,
                                run_res,
                                &lang_now,
                            );
                            cx.emit(OpenBotWorkspaceEvent::AutomationsChanged);
                            cx.emit(OpenBotWorkspaceEvent::ShowToast {
                                message: msg,
                                duration_ms: 3_000,
                            });
                            cx.notify();
                        });
                    })
                    .detach();
                } else {
                    self.automations_studio.running_workflow_id = None;
                }
            }
            AutomationHostEffect::ResumeTakeover {
                run_id,
                workflow_id,
                approve,
            } => {
                if let Some((svc, rt_handle)) = svc_and_handle {
                    let decision = if !approve {
                        fabushi_harness::ResumeDecision::Reject {
                            reason: Some("Cancelled from Fabushi Automations Studio".to_string()),
                        }
                    } else if matches!(
                        svc.get_run(&run_id).ok().flatten().map(|r| r.status),
                        Some(fabushi_harness::WorkflowRunStatus::PausedForApproval)
                    ) {
                        fabushi_harness::ResumeDecision::Approve {
                            payload: serde_json::Value::Null,
                        }
                    } else {
                        fabushi_harness::ResumeDecision::TakeoverCompleted {
                            payload: serde_json::Value::Null,
                            resume_step_index: None,
                        }
                    };
                    let rid_bg = run_id.clone();
                    let svc_bg = Arc::clone(&svc);
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        let join_res = rt_handle
                            .spawn(async move {
                                svc_bg
                                    .resume_checkpoint(&rid_bg, decision)
                                    .await
                                    .map_err(|e| e.to_string())
                            })
                            .await;
                        let res = match join_res {
                            Ok(inner) => inner,
                            Err(e) => Err(format!("Task join error: {e}")),
                        };
                        let _ = weak.update(app, |this, cx| {
                            let lang_now = this.lang_id.clone();
                            let msg = this.automations_studio.finish_async_run(
                                &svc,
                                &workflow_id,
                                res,
                                &lang_now,
                            );
                            cx.emit(OpenBotWorkspaceEvent::AutomationsChanged);
                            cx.emit(OpenBotWorkspaceEvent::ShowToast {
                                message: msg,
                                duration_ms: 3_000,
                            });
                            cx.notify();
                        });
                    })
                    .detach();
                } else {
                    self.automations_studio.running_workflow_id = None;
                }
            }
        }
        cx.notify();
    }

    /// Applies a [`UsageAndCreditsUiAction`] directly to `self.usage_credits` / `self.active_page`.
    /// Returns `(changed, should_emit_event)`.
    pub fn apply_usage_action_state(&mut self, action: &UsageAndCreditsUiAction) -> (bool, bool) {
        match action {
            UsageAndCreditsUiAction::SelectRangeDays(days) => {
                self.usage_credits.selected_range_days = (*days).clamp(1, 365);
                self.usage_credits.open_popover = UsageOpenPopover::None;
                self.usage_credits.machine_popover_open = false;
                self.usage_credits.hovered_chart_bucket = None;
                self.usage_credits.is_loading = true;
                self.usage_credits.sync_error = None;
                (true, true)
            }
            UsageAndCreditsUiAction::SelectMetricMode(mode) => {
                self.usage_credits.metric_mode = *mode;
                self.usage_credits.open_popover = UsageOpenPopover::None;
                self.usage_credits.machine_popover_open = false;
                self.usage_credits.hovered_chart_bucket = None;
                (true, true)
            }
            UsageAndCreditsUiAction::SelectAgentFilter(agent_id) => {
                self.usage_credits.selected_agent_id = agent_id.clone();
                self.usage_credits.open_popover = UsageOpenPopover::None;
                self.usage_credits.machine_popover_open = false;
                self.usage_credits.hovered_chart_bucket = None;
                self.usage_credits.is_loading = true;
                self.usage_credits.sync_error = None;
                (true, true)
            }
            UsageAndCreditsUiAction::SelectBreakdownTab(tab) => {
                self.usage_credits.breakdown_tab = *tab;
                (true, true)
            }
            UsageAndCreditsUiAction::ToggleMachinePopover => {
                let next_open = self.usage_credits.open_popover != UsageOpenPopover::Machine
                    && !self.usage_credits.machine_popover_open;
                self.usage_credits.open_popover = if next_open {
                    UsageOpenPopover::Machine
                } else {
                    UsageOpenPopover::None
                };
                self.usage_credits.machine_popover_open = next_open;
                (true, true)
            }
            UsageAndCreditsUiAction::TogglePopover(pop) => {
                let next = if self.usage_credits.open_popover == *pop {
                    UsageOpenPopover::None
                } else {
                    *pop
                };
                self.usage_credits.open_popover = next;
                self.usage_credits.machine_popover_open = next == UsageOpenPopover::Machine;
                (true, true)
            }
            UsageAndCreditsUiAction::ClosePopovers => {
                self.usage_credits.open_popover = UsageOpenPopover::None;
                self.usage_credits.machine_popover_open = false;
                (true, true)
            }
            UsageAndCreditsUiAction::HoverChartBucket(idx) => {
                if self.usage_credits.hovered_chart_bucket == *idx {
                    return (false, false);
                }
                self.usage_credits.hovered_chart_bucket = *idx;
                (true, false)
            }
            UsageAndCreditsUiAction::HoverMachineMeter(hovered) => {
                if self.usage_credits.machine_meter_hovered == *hovered {
                    return (false, false);
                }
                self.usage_credits.machine_meter_hovered = *hovered;
                (true, false)
            }
            UsageAndCreditsUiAction::OpenStorage => {
                self.usage_credits.open_popover = UsageOpenPopover::None;
                self.usage_credits.machine_popover_open = false;
                self.select_page(OpenBotPage::Library);
                (true, true)
            }
            UsageAndCreditsUiAction::ToggleAboutEstimates => {
                self.usage_credits.about_estimates_open = !self.usage_credits.about_estimates_open;
                (true, true)
            }
            UsageAndCreditsUiAction::Refresh => {
                self.usage_credits.open_popover = UsageOpenPopover::None;
                self.usage_credits.machine_popover_open = false;
                self.usage_credits.is_loading = true;
                self.usage_credits.sync_error = None;
                (true, true)
            }
            UsageAndCreditsUiAction::BuyCredits => {
                self.usage_credits.open_popover = UsageOpenPopover::None;
                self.usage_credits.machine_popover_open = false;
                self.usage_credits.sync_error = None;
                (true, true)
            }
            UsageAndCreditsUiAction::MoveCredits => {
                self.usage_credits.open_popover = UsageOpenPopover::None;
                self.usage_credits.machine_popover_open = false;
                (true, true)
            }
        }
    }

    fn on_usage_action(&mut self, action: UsageAndCreditsUiAction, cx: &mut Context<Self>) {
        let (changed, emit_event) = self.apply_usage_action_state(&action);
        if !changed {
            return;
        }
        if emit_event {
            cx.emit(OpenBotWorkspaceEvent::UsageAction(action));
        }
        cx.notify();
    }
}

impl Render for OpenBotWorkspaceShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette.clone();
        let is_zh = self.lang_id.starts_with("zh");
        let now_sec = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let body: Div = match self.active_page {
            OpenBotPage::Workflows => {
                let inner_surface = match self.workflow_canvas.view_mode {
                    WorkflowStudioViewMode::Canvas => render_workflow_canvas_interactive(
                        &self.workflow_canvas,
                        &palette,
                        &self.lang_id,
                        now_sec,
                        cx,
                        Self::apply_workflow_ui_action_cx,
                        Self::workflow_canvas_pointer_down,
                        Self::workflow_node_pointer_down,
                        Self::workflow_canvas_pointer_move,
                        Self::workflow_canvas_pointer_up,
                        Self::workflow_canvas_scroll_wheel,
                    ),
                    WorkflowStudioViewMode::Automations => render_automations_studio(
                        &self.automations_studio,
                        &palette,
                        &self.lang_id,
                        cx,
                        Self::on_automation_studio_action,
                    ),
                };
                if self.workflow_canvas.window_topbar_hosted {
                    inner_surface
                } else {
                    let is_dark = palette.scheme == OpenBotColorScheme::Dark;
                    let bar_bg = if is_dark { rgb(0x15181e) } else { rgb(0xe8eaef) };
                    let border_col = if is_dark {
                        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.08 }
                    } else {
                        Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.09 }
                    };
                    let switcher = render_workflow_view_mode_switcher(
                        self.workflow_canvas.view_mode,
                        &palette,
                        &self.lang_id,
                        cx,
                        |this, next_mode, cx| {
                            this.set_workflow_view_mode(next_mode);
                            cx.notify();
                        },
                    );
                    div()
                        .flex_1()
                        .size_full()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(
                            div()
                                .id("fabushi-workflows-standalone-topbar")
                                .h(px(38.0))
                                .px(px(12.0))
                                .bg(bar_bg)
                                .border_b_1()
                                .border_color(border_col)
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(10.0))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary())
                                                .child(if is_zh {
                                                    "Fabushi 工作流与自动化"
                                                } else {
                                                    "Fabushi Workflows & Automations"
                                                }),
                                        )
                                        .child(switcher),
                                ),
                        )
                        .child(div().flex_1().min_h(px(0.0)).size_full().child(inner_surface))
                }
            }
            OpenBotPage::Usage => render_usage_and_credits_interactive_with_rings(
                &self.usage_credits,
                &self.usage_rings,
                &palette,
                &self.lang_id,
                cx,
                Self::on_usage_action,
            ),
            OpenBotPage::Credits => render_credits_wallet_interactive(
                &self.usage_credits,
                &palette,
                &self.lang_id,
                cx,
                Self::on_usage_action,
            ),
            OpenBotPage::Library => render_library_panel(&self.library_panel, &palette),
            _ => div()
                .flex_1()
                .size_full()
                .p(px(28.0))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary())
                        .child(if is_zh {
                            "Fabushi 统一工作台"
                        } else {
                            "Fabushi Unified Workspace"
                        }),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(palette.text_secondary())
                        .child(if is_zh {
                            "所有智能体、工作流、工具与记忆已统一收口至 Fabushi 会话与工作区。"
                        } else {
                            "All agents, workflows, tools, and memory are unified in Fabushi Chats & Workspace."
                        }),
                )
                .when(!self.agents.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(palette.text_muted())
                            .child(format!(
                                "{}: {}",
                                if is_zh { "活跃智能体" } else { "Active agents" },
                                self.agents.len()
                            )),
                    )
                }),
        };

        div()
            .id("fabushi-workspace-shell-root")
            .size_full()
            .bg(if self.active_page == OpenBotPage::Workflows {
                palette
                    .rgba("--openbot-bg-frame")
                    .unwrap_or_else(|| palette.bg_canvas())
            } else {
                palette.bg_canvas()
            })
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(body)
    }
}

#[cfg(test)]
mod pre_auth_workflow_tests {
    use super::*;
    use std::collections::BTreeMap;

    use crate::views::app_shell::bot_fusion_runtime::{
        RoutineRunRequest, RoutineSaveRequest, WorkflowRunRequest, WorkflowSaveRequest,
    };
    use fabushi_ui_specs::contracts::routines::{
        RoutineLimitPolicy, RoutineMissedPolicy, RoutineRunKind, RoutineRunPlace,
    };
    use fabushi_ui_specs::contracts::workflows::{
        WorkflowEdge, WorkflowFieldValue, WorkflowGraph, WorkflowNode, WorkflowNodeKind,
        WorkflowPoint, WorkflowPortType,
    };

    #[std::prelude::v1::test]
    fn pre_auth_ensure_workflow_runtime_wires_service_and_executors_without_unavailable() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut ws = OpenBotWorkspaceShell::with_data_dir(tmp.path());
        let rt = ws
            .ensure_workflow_runtime()
            .expect("standalone pre-auth workflow runtime must open");
        assert!(
            rt.workflow_service().is_some(),
            "pre-auth fallback runtime must wire FabushiWorkflowService"
        );
        assert!(tmp.path().join(FABUSHI_STATE_DB_FILE).exists());

        let mut run_fields = BTreeMap::new();
        run_fields.insert(
            "run_mode".to_string(),
            WorkflowFieldValue::Text("shell_script".to_string()),
        );
        run_fields.insert(
            "interpreter".to_string(),
            WorkflowFieldValue::Text("sh".to_string()),
        );
        run_fields.insert(
            "inline_script".to_string(),
            WorkflowFieldValue::Text("echo preauth_ok:$FABUSHI_WORKFLOW_DRY_RUN".to_string()),
        );

        let graph = WorkflowGraph {
            nodes: vec![
                WorkflowNode {
                    id: "trig_1".to_string(),
                    kind: WorkflowNodeKind::Trigger,
                    at: WorkflowPoint { x: 0.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::new(),
                    schedule: None,
                },
                WorkflowNode {
                    id: "run_1".to_string(),
                    kind: WorkflowNodeKind::Run,
                    at: WorkflowPoint { x: 240.0, y: 0.0 },
                    size: None,
                    locked: None,
                    fields: run_fields,
                    schedule: None,
                },
            ],
            edges: vec![WorkflowEdge {
                id: "e1".to_string(),
                from: "trig_1".to_string(),
                to: "run_1".to_string(),
                port_type: WorkflowPortType::Json,
                branch: None,
            }],
            strokes: Vec::new(),
        };

        let saved = rt
            .workflows()
            .save_workflow(WorkflowSaveRequest {
                workflow_id: None,
                title: "Pre-Auth Script".to_string(),
                graph,
                raw_json_bytes: None,
                allow_loops: false,
                base_revision: None,
            })
            .expect("save pre-auth workflow");
        let outcome = rt
            .workflows()
            .run_workflow(WorkflowRunRequest {
                workflow_id: saved.workflow_id,
                run_id: None,
                payload: Some("[dry_run] Pre-auth test".to_string()),
                approve_node: None,
                reject_node: None,
                idempotency_key: None,
            })
            .expect("pre-auth workflow must run without executor_unavailable");
        assert_eq!(outcome.status, "completed");
        let step = outcome
            .steps
            .iter()
            .find(|s| s.node_id == "run_1")
            .expect("run_1 step");
        assert!(
            step.output
                .as_deref()
                .unwrap_or("")
                .contains("preauth_ok:1"),
            "expected script output, got {:?}",
            step.output
        );

        let routine = rt
            .routines()
            .save_routine(RoutineSaveRequest {
                owner_id: "preauth_bot".to_string(),
                routine_id: None,
                is_channel: false,
                name: "Pre-Auth Routine".to_string(),
                instruction: "sh: echo preauth_routine_ok".to_string(),
                timezone: "UTC".to_string(),
                active: true,
                schedule: None,
                webhook_event_type: None,
                webhook_filters: Vec::new(),
                webhook_secret: None,
                limit_policy: RoutineLimitPolicy::Wait,
                missed_policy: RoutineMissedPolicy::Skip,
                run_in: RoutineRunPlace::Chat,
            })
            .expect("save pre-auth routine");
        let routine_out = rt
            .routines()
            .run_routine(RoutineRunRequest {
                owner_id: "preauth_bot".to_string(),
                routine_id: routine.id,
                is_channel: false,
                kind: RoutineRunKind::Manual,
                source: None,
                payload: None,
                wait_id: None,
                quiet_no_update: false,
                report_text: None,
                await_events: Vec::new(),
            })
            .expect("pre-auth routine must run without routine_executor_unavailable");
        assert_eq!(routine_out.status, "completed");
    }

    #[tokio::test]
    async fn set_workflow_service_reuses_canonical_harness_service_without_duplicate() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let harness = crate::views::app_shell::fabushi_local_harness::FabushiLocalHarness::open_ephemeral(
            tmp.path(),
            tmp.path(),
            None,
        )
        .expect("open ephemeral harness");
        let canonical_svc = harness.workflow_service();
        let handle = tokio::runtime::Handle::current();

        // 1. Even if fallback runtime was opened first (pre-auth), binding canonical service upgrades it.
        let mut ws = OpenBotWorkspaceShell::with_data_dir(tmp.path().join("ws_upgrade"));
        let initial_rt = ws.ensure_workflow_runtime().expect("fallback runtime");
        assert!(
            !Arc::ptr_eq(
                initial_rt.workflow_service().expect("fallback svc"),
                &canonical_svc
            ),
            "before binding, fallback service is distinct"
        );
        ws.set_workflow_service(Arc::clone(&canonical_svc), handle.clone());
        let upgraded_rt = ws.ensure_workflow_runtime().expect("upgraded runtime");
        assert!(
            Arc::ptr_eq(
                upgraded_rt.workflow_service().expect("upgraded svc"),
                &canonical_svc
            ),
            "set_workflow_service must replace fallback duplicate with canonical harness service"
        );

        // 2. When canonical service is bound before ensure_workflow_runtime, no fallback DB is opened.
        let fresh_dir = tmp.path().join("ws_fresh");
        let mut ws_fresh = OpenBotWorkspaceShell::with_data_dir(&fresh_dir);
        ws_fresh.set_workflow_service(Arc::clone(&canonical_svc), handle);
        let rt = ws_fresh.ensure_workflow_runtime().expect("canonical runtime");
        assert!(Arc::ptr_eq(
            rt.workflow_service().expect("canonical svc"),
            &canonical_svc
        ));
        assert!(
            !fresh_dir.join(FABUSHI_STATE_DB_FILE).exists(),
            "must not open a duplicate fabushi_state.db when canonical service is supplied"
        );
    }

    #[tokio::test]
    async fn dual_view_canvas_and_automations_studio_share_workflows_and_plugins() {
        use fabushi_harness::workflows::{
            CreateWorkflowInput, DurableWorkflow, WorkflowExecutionMode,
        };
        use fabushi_harness::scheduler::MisfirePolicy;

        let tmp = tempfile::tempdir().expect("tempdir");
        let harness = crate::views::app_shell::fabushi_local_harness::FabushiLocalHarness::open_ephemeral(
            tmp.path(),
            tmp.path(),
            None,
        )
        .expect("open ephemeral harness");
        let svc = harness.workflow_service();
        let handle = tokio::runtime::Handle::current();

        svc.create_workflow(CreateWorkflowInput {
            owner_bot_id: Some("bot-ops".to_string()),
            owner_user_id: None,
            target_chat_id: None,
            deliver_to_chat: true,
            mode: WorkflowExecutionMode::ZeroTokenWorkflow,
            workflow: DurableWorkflow::plugin_invoke(
                "wf_plugin_demo",
                "Plugin Demo Flow",
                "manual",
                "com.fabushi.demo-plugin",
                Some("check".to_string()),
                BTreeMap::new(),
            ),
            schedule: None,
            misfire_policy: MisfirePolicy::Skip,
            enabled: true,
            source_plugin_app_id: None,
            source_plugin_automation_id: None,
            has_plugin_ui: false,
        })
        .expect("seed workflow");

        let mut ws = OpenBotWorkspaceShell::with_data_dir(tmp.path().join("ws_dual"));
        ws.set_workflow_service(Arc::clone(&svc), handle);
        ws.sync_installed_plugins(vec![InstalledPluginPickerItem {
            app_id: "com.fabushi.demo-plugin".to_string(),
            slug: "demo-plugin".to_string(),
            name: "Demo Plugin".to_string(),
            has_ui: false,
            has_zero_token_automations: true,
            automation_ids: vec!["check".to_string()],
        }]);
        ws.open_workflows_page();

        // Default view mode is Canvas, and plugins are synced to both Canvas & Automations Studio.
        assert_eq!(ws.workflow_view_mode(), WorkflowStudioViewMode::Canvas);
        assert_eq!(ws.workflow_canvas.available_plugins.len(), 1);
        assert_eq!(ws.automations_studio.available_plugins.len(), 1);
        assert_eq!(
            ws.workflow_canvas.plugin_display_name("com.fabushi.demo-plugin"),
            "Demo Plugin"
        );

        // Switch to Automations (`列表与历史`) via WorkflowUiAction::SetViewMode.
        ws.dispatch_workflow_action(WorkflowUiAction::SetViewMode(
            WorkflowStudioViewMode::Automations,
        ));
        assert_eq!(ws.workflow_view_mode(), WorkflowStudioViewMode::Automations);
        assert!(
            ws.automations_studio
                .items
                .iter()
                .any(|it| it.workflow_id == "wf_plugin_demo")
        );

        // Clicking `在画布中编排` opens that exact automation as a live editable Canvas graph!
        ws.open_automation_in_canvas("wf_plugin_demo");
        assert_eq!(ws.workflow_view_mode(), WorkflowStudioViewMode::Canvas);
        assert!(ws.workflow_canvas.has_active_workflow);
        assert_eq!(ws.workflow_canvas.workflow_id, "wf_plugin_demo");
        let plugin_node = ws
            .workflow_canvas
            .graph
            .nodes
            .iter()
            .find(|n| n.kind == WorkflowNodeKind::Run)
            .expect("projected Run(plugin_app) node");
        assert_eq!(
            plugin_node.fields.get("pluginAppId"),
            Some(&WorkflowFieldValue::Text(
                "com.fabushi.demo-plugin".to_string()
            ))
        );
    }
}
