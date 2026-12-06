//! Unified Fabushi Usage, Library & Workspace shell view.
//!
//! Replaces the legacy 2,912-line parallel OpenBot workspace shell with a focused GPUI host
//! for Usage/Credits telemetry, Machine/Storage metrics, and unified Fabushi workspace routing.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::views::app_shell::bot_fusion_runtime::FabushiBotFusionRuntime;
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::theme::TdesktopThemePalette;
use crate::theme::openbot_palette::{OpenBotColorScheme, OpenBotPalette};

use super::secondary_pages::{
    CreditLedgerEntry, LibraryPanelState, UsageAndCreditsState, UsageAndCreditsUiAction,
    UsageOpenPopover, render_credits_wallet_interactive, render_library_panel,
    render_usage_and_credits_interactive_with_rings,
};
use super::shell_state::{OpenBotPage, OpenBotShellState, ServerPlatform, UsageRingMetric};
use super::workflow_canvas::WorkflowCanvasState;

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
    pub workflow_canvas: WorkflowCanvasState,
    pub agents: Vec<WorkspaceAgentEntry>,
    pub window_width_px: u32,
    pub active_input_draft: String,
    workflow_runtime: Option<Arc<FabushiBotFusionRuntime>>,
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
            workflow_canvas: WorkflowCanvasState::default(),
            agents: Vec::new(),
            window_width_px: 1200,
            active_input_draft: String::new(),
            workflow_runtime: None,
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
        self.workflow_runtime = Some(runtime);
    }

    pub fn sync_workflow_agents(&mut self, live_agents: Vec<(String, String)>) {
        self.agents = live_agents
            .into_iter()
            .map(|(id, name)| WorkspaceAgentEntry { id, name })
            .collect();
    }

    pub fn hydrate_workflows_live(&mut self) {
        self.workflow_canvas.hydrated_from_store = true;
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
    }

    pub fn active_input_text(&self) -> &str {
        &self.active_input_draft
    }

    pub fn clear_active_input(&mut self) {
        self.active_input_draft.clear();
    }

    pub fn handle_text_input(&mut self, text: &str) {
        self.active_input_draft.push_str(text);
    }

    pub fn handle_backspace(&mut self) {
        self.active_input_draft.pop();
    }

    pub fn handle_delete(&mut self) {
        self.active_input_draft.clear();
    }

    pub fn handle_enter(&mut self, _submit_mod: bool) {}

    pub fn handle_tab(&mut self) {}

    pub fn handle_escape(&mut self) {}

    pub fn handle_shortcut(&mut self, _chord: &super::command_palette::ShortcutChord) -> bool {
        false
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
        let body: Div = match self.active_page {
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
            .bg(palette.bg_canvas())
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(body)
    }
}
