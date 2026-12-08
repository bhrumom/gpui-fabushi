//! Always-Visible Session Telemetry HUD (`OC-F32`).
//!
//! Displays live session state in one compact Fabushi strip:
//! - Active model readout
//! - `Build` / `Plan` / `Explore` agent mode pill (reusing `gpui_telegram_agent::opencode::AgentMode`)
//! - Context window utilization percentage (`context_percent`)
//! - Turn throughput in tokens/sec via `opencode_core::TurnTpsCalculator`
//! - Live session cost (`USD`)
//! - Plan allowance / quota pill
//! - Live LSP diagnostics badge (`errors` / `warnings`)
//! - Authoritative `opencode_core::SessionRunState` indicator

use gpui::prelude::FluentBuilder;
use gpui::*;
pub use gpui_telegram_agent::opencode::AgentMode;
use opencode_core::{LiveActivity, SessionRunState, StepTiming, TurnTpsCalculator};

use crate::app::preferences::BotExecutionMode;
use crate::theme::TdesktopThemePalette;

/// Live execution location & credential boundary state displayed in the Session HUD badge and popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionLocationHudState {
    pub bot_user_id: u64,
    pub bot_display_name: String,
    pub is_local: bool,
    pub mode: BotExecutionMode,
    pub locked_to_cloud: bool,
    pub reason: String,
    pub workspace_path: Option<String>,
    pub credential_summary: String,
}

impl ExecutionLocationHudState {
    /// Compact pill label shown in the top Session HUD strip (`本机` / `云端`, or `Local` / `Cloud`).
    pub fn pill_label(&self, lang_id: &str) -> &'static str {
        let is_zh = lang_id.starts_with("zh");
        if self.is_local {
            if is_zh { "本机" } else { "Local" }
        } else if is_zh {
            "云端"
        } else {
            "Cloud"
        }
    }

    /// Surface title shown in the execution popover header.
    pub fn surface_title(&self, lang_id: &str) -> &'static str {
        let is_zh = lang_id.starts_with("zh");
        if self.is_local {
            if is_zh {
                "本机进程内执行"
            } else {
                "Local In-Process Execution"
            }
        } else if is_zh {
            "云端托管执行"
        } else {
            "Cloud-Hosted Execution"
        }
    }
}

/// Live LSP diagnostics counters surfaced in the Session HUD.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LspDiagnosticsSummary {
    pub errors: usize,
    pub warnings: usize,
    pub server_name: Option<String>,
}

impl LspDiagnosticsSummary {
    pub fn is_clean(&self) -> bool {
        self.errors == 0 && self.warnings == 0
    }

    pub fn badge_text(&self) -> String {
        if self.errors == 0 && self.warnings == 0 {
            "LSP ✓".to_string()
        } else if self.errors > 0 && self.warnings > 0 {
            format!("LSP {}E {}W", self.errors, self.warnings)
        } else if self.errors > 0 {
            format!("LSP {}E", self.errors)
        } else {
            format!("LSP {}W", self.warnings)
        }
    }
}

/// Live plan allowance / quota pill summary displayed in the Session HUD.
#[derive(Debug, Clone, PartialEq)]
pub struct QuotaPillState {
    pub label: String,
    pub remaining_pct: f32,
    pub is_limited: bool,
    pub plan_tier: String,
}

impl Default for QuotaPillState {
    fn default() -> Self {
        Self {
            label: "Quota".to_string(),
            remaining_pct: 100.0,
            is_limited: false,
            plan_tier: "Fabushi Go".to_string(),
        }
    }
}

/// Interactive intents emitted when clicking or hovering pills on the Session HUD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionHudAction {
    CycleAgentMode,
    OpenModelPicker,
    OpenContextPopover,
    OpenUsageQuota,
    OpenLspDiagnostics,
    OpenReviewPanel,
    ToggleExecutionPopover,
    HoverExecutionBadge(bool),
    HoverExecutionPopover(bool),
    DismissExecutionPopover,
    CopyExecutionWorkspace(String),
    SetBotExecutionMode {
        bot_user_id: u64,
        mode: BotExecutionMode,
    },
    OpenExecutionWorkspace(String),
    OpenAiProvidersSettings,
}

/// Authoritative telemetry state for the always-visible Session HUD.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionHudState {
    pub model_label: String,
    pub provider_label: String,
    pub agent_mode: AgentMode,
    pub context_used_tokens: u64,
    pub context_limit_tokens: u64,
    pub context_percent: f32,
    pub step_timings: Vec<StepTiming>,
    pub tps: Option<f64>,
    pub cost_usd: f64,
    pub quota: Option<QuotaPillState>,
    pub lsp_diagnostics: LspDiagnosticsSummary,
    pub run_state: SessionRunState,
    pub execution_location: Option<ExecutionLocationHudState>,
}

impl Default for SessionHudState {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionHudState {
    pub fn new() -> Self {
        Self {
            model_label: String::new(),
            provider_label: String::new(),
            agent_mode: AgentMode::Build,
            context_used_tokens: 0,
            context_limit_tokens: 0,
            context_percent: 0.0,
            step_timings: Vec::new(),
            tps: None,
            cost_usd: 0.0,
            quota: None,
            lsp_diagnostics: LspDiagnosticsSummary::default(),
            run_state: SessionRunState::Idle,
            execution_location: None,
        }
    }

    pub fn set_execution_location(&mut self, location: Option<ExecutionLocationHudState>) -> bool {
        if self.execution_location == location {
            return false;
        }
        self.execution_location = location;
        true
    }

    pub fn set_model(&mut self, provider: impl Into<String>, model: impl Into<String>) {
        self.provider_label = provider.into();
        self.model_label = model.into();
    }

    pub fn set_agent_mode(&mut self, mode: AgentMode) {
        self.agent_mode = mode;
    }

    pub fn cycle_agent_mode(&mut self, reverse: bool) -> AgentMode {
        self.agent_mode = if reverse {
            self.agent_mode.cycle_prev()
        } else {
            self.agent_mode.cycle_next()
        };
        self.agent_mode
    }

    pub fn update_context(&mut self, used_tokens: u64, limit_tokens: u64) {
        self.context_used_tokens = used_tokens;
        self.context_limit_tokens = limit_tokens;
        self.context_percent = if limit_tokens > 0 {
            ((used_tokens as f64 / limit_tokens as f64) * 100.0).clamp(0.0, 100.0) as f32
        } else {
            0.0
        };
    }

    /// Records completed/in-flight turn step timings and recomputes weighted TPS
    /// via [`TurnTpsCalculator::compute`], excluding TTFT and tool wait time.
    pub fn record_step_timings(&mut self, steps: Vec<StepTiming>) -> Option<f64> {
        self.step_timings = steps;
        self.tps = TurnTpsCalculator::compute(&self.step_timings);
        self.tps
    }

    pub fn turn_tps(&self) -> Option<f64> {
        self.tps
    }

    pub fn set_cost_usd(&mut self, cost_usd: f64) {
        self.cost_usd = if cost_usd.is_finite() && cost_usd >= 0.0 {
            cost_usd
        } else {
            0.0
        };
    }

    pub fn set_quota(&mut self, quota: Option<QuotaPillState>) {
        self.quota = quota;
    }

    pub fn set_lsp_diagnostics(
        &mut self,
        errors: usize,
        warnings: usize,
        server_name: Option<String>,
    ) {
        self.lsp_diagnostics = LspDiagnosticsSummary {
            errors,
            warnings,
            server_name,
        };
    }

    pub fn sync_run_state(&mut self, run_state: SessionRunState) {
        self.run_state = run_state;
    }

    pub fn agent_mode_label(&self) -> &'static str {
        match self.agent_mode {
            AgentMode::Build => "Build",
            AgentMode::Plan => "Plan",
            AgentMode::Explore => "Explore",
        }
    }

    pub fn formatted_context_pct(&self) -> String {
        format!("{:.0}%", self.context_percent.clamp(0.0, 100.0))
    }

    pub fn formatted_tps(&self) -> String {
        match self.tps {
            Some(val) if val.is_finite() && val > 0.0 => format!("{val:.1} tok/s"),
            _ => "-- tok/s".to_string(),
        }
    }

    pub fn formatted_cost(&self) -> String {
        if self.cost_usd >= 1.0 {
            format!("${:.2}", self.cost_usd)
        } else if self.cost_usd > 0.0 {
            format!("${:.4}", self.cost_usd)
        } else {
            "$0.00".to_string()
        }
    }

    pub fn run_state_badge(&self) -> (&'static str, bool) {
        match &self.run_state {
            SessionRunState::Idle => ("Ready", false),
            SessionRunState::Stopping { .. } => ("Stopping…", true),
            SessionRunState::Interrupted { .. } => ("Interrupted", false),
            SessionRunState::Running(activity) => match activity {
                LiveActivity::Preparing => ("Preparing", true),
                LiveActivity::WaitingUser => ("Waiting", true),
                LiveActivity::Retrying { .. } => ("Retrying", true),
                LiveActivity::Thinking => ("Thinking", true),
                LiveActivity::WaitingShell { .. } => ("Shell", true),
                LiveActivity::WaitingScript { .. } => ("Script", true),
                LiveActivity::WaitingSubagents { .. } => ("Subagents", true),
                LiveActivity::Working => ("Working", true),
            },
        }
    }
}

fn mode_badge_colors(mode: AgentMode, is_dark: bool) -> (Rgba, Rgba) {
    match mode {
        AgentMode::Build => (
            TdesktopThemePalette::rgba_with_alpha(0x3B82F6, if is_dark { 0.22 } else { 0.14 }),
            rgb(if is_dark { 0x93C5FD } else { 0x1D4ED8 }),
        ),
        AgentMode::Plan => (
            TdesktopThemePalette::rgba_with_alpha(0xF59E0B, if is_dark { 0.22 } else { 0.14 }),
            rgb(if is_dark { 0xFCD34D } else { 0xB45309 }),
        ),
        AgentMode::Explore => (
            TdesktopThemePalette::rgba_with_alpha(0x22C55E, if is_dark { 0.22 } else { 0.14 }),
            rgb(if is_dark { 0x86EFAC } else { 0x15803D }),
        ),
    }
}

fn context_badge_color(pct: f32, is_dark: bool) -> Rgba {
    if pct >= 85.0 {
        rgb(if is_dark { 0xF87171 } else { 0xDC2626 })
    } else if pct >= 65.0 {
        rgb(if is_dark { 0xFBBF24 } else { 0xB45309 })
    } else {
        rgb(if is_dark { 0x4ADE80 } else { 0x15803D })
    }
}

/// Renders the always-visible interactive Session HUD strip.
pub fn render_session_hud<V: 'static>(
    state: &SessionHudState,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, SessionHudAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let is_dark = palette.mode.is_dark();
    let is_zh = lang_id.starts_with("zh");
    let ob = palette.openbot_palette();
    let bar_bg = if is_dark {
        rgb(0x161618)
    } else {
        rgb(0xF5F6F8)
    };
    let border = ob.border_hairline();
    let pill_bg =
        TdesktopThemePalette::rgba_with_alpha(palette.border_fg, if is_dark { 0.24 } else { 0.20 });
    let text_primary = rgb(palette.text_primary);
    let text_muted = rgb(palette.text_secondary);

    let (mode_bg, mode_fg) = mode_badge_colors(state.agent_mode, is_dark);
    let mode_label = state.agent_mode_label();
    let model_text = if state.model_label.trim().is_empty() {
        if is_zh {
            "默认模型".to_string()
        } else {
            "Default Model".to_string()
        }
    } else {
        state.model_label.clone()
    };

    let ctx_pct_color = context_badge_color(state.context_percent, is_dark);
    let lsp_fg = if state.lsp_diagnostics.errors > 0 {
        rgb(if is_dark { 0xF87171 } else { 0xDC2626 })
    } else if state.lsp_diagnostics.warnings > 0 {
        rgb(if is_dark { 0xFBBF24 } else { 0xB45309 })
    } else {
        rgb(if is_dark { 0x4ADE80 } else { 0x15803D })
    };

    let (run_label, run_active) = state.run_state_badge();
    let run_dot_color = if state.run_state.is_stopping() {
        rgb(0xF59E0B)
    } else if run_active {
        rgb(palette.accent)
    } else {
        rgb(0x22C55E)
    };

    let act_mode = on_action.clone();
    let act_model = on_action.clone();
    let act_exec_toggle = on_action.clone();
    let act_exec_hover = on_action.clone();
    let act_ctx = on_action.clone();
    let act_quota = on_action.clone();
    let act_lsp = on_action;

    let exec_pill_spec = state.execution_location.as_ref().map(|loc| {
        let (dot_col, bg_col, fg_col, border_col) = if loc.is_local {
            (
                rgb(0x22C55E),
                TdesktopThemePalette::rgba_with_alpha(0x22C55E, if is_dark { 0.18 } else { 0.13 }),
                rgb(if is_dark { 0x86EFAC } else { 0x15803D }),
                TdesktopThemePalette::rgba_with_alpha(0x22C55E, if is_dark { 0.36 } else { 0.28 }),
            )
        } else if loc.locked_to_cloud {
            (
                rgb(0xF59E0B),
                TdesktopThemePalette::rgba_with_alpha(0xF59E0B, if is_dark { 0.18 } else { 0.13 }),
                rgb(if is_dark { 0xFCD34D } else { 0xB45309 }),
                TdesktopThemePalette::rgba_with_alpha(0xF59E0B, if is_dark { 0.36 } else { 0.28 }),
            )
        } else {
            (
                rgb(0x3B82F6),
                TdesktopThemePalette::rgba_with_alpha(0x3B82F6, if is_dark { 0.18 } else { 0.13 }),
                rgb(if is_dark { 0x93C5FD } else { 0x1D4ED8 }),
                TdesktopThemePalette::rgba_with_alpha(0x3B82F6, if is_dark { 0.36 } else { 0.28 }),
            )
        };
        (loc.pill_label(lang_id), dot_col, bg_col, fg_col, border_col)
    });

    let quota_copy = state.quota.as_ref().map(|q| {
        let pct = q.remaining_pct.clamp(0.0, 100.0);
        if q.is_limited {
            format!("{} · Limit", q.plan_tier)
        } else {
            format!("{} {pct:.0}%", q.label)
        }
    });
    let quota_limited = state.quota.as_ref().is_some_and(|q| q.is_limited);

    div()
        .id("stage-session-hud")
        .w_full()
        .min_h(px(30.0))
        .px(px(12.0))
        .py(px(4.0))
        .bg(bar_bg)
        .border_b_1()
        .border_color(border)
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id("hud-agent-mode-pill")
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .bg(mode_bg)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            act_mode(this, SessionHudAction::CycleAgentMode, cx);
                        }))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(mode_fg)
                        .child(mode_label),
                )
                .child(
                    div()
                        .id("hud-model-pill")
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .bg(pill_bg)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            act_model(this, SessionHudAction::OpenModelPicker, cx);
                        }))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(text_primary)
                        .child(model_text),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .px(px(5.0))
                        .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(run_dot_color))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(text_muted)
                                .child(run_label),
                        ),
                )
                .when_some(exec_pill_spec, |row, (lbl, dot_col, bg_col, fg_col, border_col)| {
                    row.child(
                        div()
                            .id("hud-execution-location-pill")
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(999.0))
                            .bg(bg_col)
                            .border_1()
                            .border_color(border_col)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(4.5))
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                act_exec_hover(
                                    this,
                                    SessionHudAction::HoverExecutionBadge(*hovered),
                                    cx,
                                );
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_exec_toggle(
                                        this,
                                        SessionHudAction::ToggleExecutionPopover,
                                        cx,
                                    );
                                }),
                            )
                            .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(dot_col))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(fg_col)
                                    .child(lbl),
                            ),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id("hud-context-pct-pill")
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .bg(pill_bg)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            act_ctx(this, SessionHudAction::OpenContextPopover, cx);
                        }))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ctx_pct_color)
                        .child(format!("Ctx {}", state.formatted_context_pct())),
                )
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .bg(pill_bg)
                        .text_size(px(11.0))
                        .text_color(text_muted)
                        .child(state.formatted_tps()),
                )
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .bg(pill_bg)
                        .text_size(px(11.0))
                        .text_color(text_primary)
                        .child(state.formatted_cost()),
                )
                .when_some(quota_copy, |el, q_text| {
                    let q_fg = if quota_limited {
                        rgb(if is_dark { 0xFBBF24 } else { 0xB45309 })
                    } else {
                        text_muted
                    };
                    el.child(
                        div()
                            .id("hud-quota-pill")
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .bg(pill_bg)
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                act_quota(this, SessionHudAction::OpenUsageQuota, cx);
                            }))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(q_fg)
                            .child(q_text),
                    )
                })
                .child(
                    div()
                        .id("hud-lsp-badge")
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .bg(pill_bg)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            act_lsp(this, SessionHudAction::OpenLspDiagnostics, cx);
                        }))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(lsp_fg)
                        .child(state.lsp_diagnostics.badge_text()),
                ),
        )
        .into_any_element()
}

/// Renders the hover/click Execution Location & Per-Bot Mode Popover anchored below the Session HUD.
/// Reuses the hover-bridge + click-pinned backdrop + `deferred(...).with_priority(60)` pattern.
#[allow(clippy::too_many_arguments)]
pub fn render_execution_location_popover<V: 'static>(
    info: &ExecutionLocationHudState,
    pinned_open: bool,
    top_y: f32,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, SessionHudAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let ob = palette.openbot_palette();
    let is_dark = palette.mode.is_dark();
    let is_zh = lang_id.starts_with("zh");

    let dot_col = if info.is_local {
        rgb(0x22C55E)
    } else if info.locked_to_cloud {
        rgb(0xF59E0B)
    } else {
        rgb(0x3B82F6)
    };
    let surface_bg = ob.bg_surface();
    let control_bg = ob.bg_control();
    let control_hover = ob.bg_control_hover();
    let active_bg = ob.bg_control_active();
    let border_strong = ob.border_strong_hairline();
    let border_soft = ob.border_hairline();
    let text_pri = ob.text_primary();
    let text_sec = ob.text_secondary();
    let text_mut = ob.text_muted();
    let accent_col = ob.accent();

    let bot_uid = info.bot_user_id;
    let locked = info.locked_to_cloud;
    let is_local_first = info.mode == BotExecutionMode::LocalFirst;
    let is_cloud_only = info.mode == BotExecutionMode::CloudOnly;

    let ws_path_clean = info
        .workspace_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let ws_display = ws_path_clean.clone().unwrap_or_else(|| {
        if info.is_local {
            if is_zh {
                "将在首次执行时自动创建本机工作区".to_string()
            } else {
                "Local workspace will be initialized on first turn".to_string()
            }
        } else if is_zh {
            "云端用户独立工作区（按用户隔离）".to_string()
        } else {
            "Cloud per-user isolated workspace".to_string()
        }
    });
    let cred_display = if info.credential_summary.trim().is_empty() {
        if info.is_local {
            if is_zh {
                "本机 OAuth / 本地供应商（凭证仅留存本机）".to_string()
            } else {
                "Local OAuth / Local Provider (stays on this machine)".to_string()
            }
        } else if is_zh {
            "Fabushi 云端计费网关 / 云端 API Key".to_string()
        } else {
            "Fabushi Cloud Gateway / Cloud API Key".to_string()
        }
    } else {
        info.credential_summary.clone()
    };

    let act_dismiss = on_action.clone();
    let act_close = on_action.clone();
    let act_hover = on_action.clone();
    let act_copy = on_action.clone();
    let act_open = on_action.clone();
    let act_settings = on_action.clone();
    let act_local_first = on_action.clone();
    let act_cloud_only = on_action;

    let seg_active_bg =
        TdesktopThemePalette::rgba_with_alpha(palette.accent, if is_dark { 0.24 } else { 0.15 });
    let seg_active_border =
        TdesktopThemePalette::rgba_with_alpha(palette.accent, if is_dark { 0.50 } else { 0.38 });

    let card = div()
        .id("hud-execution-location-popover")
        .w(px(352.0))
        .max_w_full()
        .p(px(12.0))
        .rounded(px(14.0))
        .bg(surface_bg)
        .border_1()
        .border_color(border_strong)
        .shadow(palette.popover_shadows())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .flex()
        .flex_col()
        .gap(px(10.0))
        // Header row: surface badge + bot name + optional close button
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(dot_col))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text_pri)
                                .child(info.surface_title(lang_id)),
                        )
                        .when(!info.bot_display_name.trim().is_empty(), |el| {
                            el.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(px(6.0))
                                    .bg(active_bg)
                                    .max_w(px(112.0))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(10.5))
                                    .text_color(text_mut)
                                    .child(info.bot_display_name.clone()),
                            )
                        }),
                )
                .when(pinned_open, |el| {
                    el.child(
                        div()
                            .id("hud-exec-popover-close")
                            .cursor_pointer()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded_full()
                            .hover(move |s| s.bg(control_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .text_color(text_mut)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_close(this, SessionHudAction::DismissExecutionPopover, cx);
                                }),
                            )
                            .child("×"),
                    )
                }),
        )
        // Reason line
        .when(!info.reason.trim().is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(11.5))
                    .text_color(text_sec)
                    .child(info.reason.clone()),
            )
        })
        // Workspace path section
        .child(
            div()
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(control_bg)
                .border_1()
                .border_color(border_soft)
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text_mut)
                                .child(if is_zh { "工作区路径" } else { "Workspace Path" }),
                        )
                        .when_some(ws_path_clean.clone(), |row, path_for_btns| {
                            let path_copy = path_for_btns.clone();
                            let path_open = path_for_btns;
                            let show_open = info.is_local;
                            let act_copy_cl = act_copy.clone();
                            let act_open_cl = act_open.clone();
                            row.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .id("hud-exec-copy-workspace-btn")
                                            .cursor_pointer()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(5.0))
                                            .bg(active_bg)
                                            .hover(move |s| s.bg(control_hover))
                                            .text_size(px(10.5))
                                            .text_color(text_pri)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    act_copy_cl(
                                                        this,
                                                        SessionHudAction::CopyExecutionWorkspace(
                                                            path_copy.clone(),
                                                        ),
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(if is_zh { "复制" } else { "Copy" }),
                                    )
                                    .when(show_open, |btns| {
                                        btns.child(
                                            div()
                                                .id("hud-exec-open-workspace-btn")
                                                .cursor_pointer()
                                                .px(px(6.0))
                                                .py(px(1.5))
                                                .rounded(px(5.0))
                                                .bg(active_bg)
                                                .hover(move |s| s.bg(control_hover))
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(accent_col)
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        act_open_cl(
                                                            this,
                                                            SessionHudAction::OpenExecutionWorkspace(
                                                                path_open.clone(),
                                                            ),
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child(if is_zh {
                                                    "打开目录"
                                                } else {
                                                    "Open Folder"
                                                }),
                                        )
                                    }),
                            )
                        }),
                )
                .child(
                    div()
                        .font_family("monospace")
                        .text_size(px(11.0))
                        .text_color(text_pri)
                        .child(ws_display),
                ),
        )
        // Active credential boundary section
        .child(
            div()
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(control_bg)
                .border_1()
                .border_color(border_soft)
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text_mut)
                                .child(if is_zh {
                                    "当前凭证来源"
                                } else {
                                    "Active Credential Boundary"
                                }),
                        )
                        .child(
                            div()
                                .id("hud-exec-open-ai-settings-btn")
                                .cursor_pointer()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(5.0))
                                .hover(move |s| s.bg(control_hover))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(accent_col)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        act_settings(
                                            this,
                                            SessionHudAction::OpenAiProvidersSettings,
                                            cx,
                                        );
                                    }),
                                )
                                .child(if is_zh {
                                    "AI 供应商设置 →"
                                } else {
                                    "AI Providers →"
                                }),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(text_sec)
                        .child(cred_display),
                ),
        )
        // Per-bot execution mode toggle section
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_mut)
                        .child(if is_zh {
                            "此机器人执行模式"
                        } else {
                            "Execution Mode for this Bot"
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .p(px(3.0))
                        .rounded(px(9.0))
                        .bg(control_bg)
                        .border_1()
                        .border_color(border_soft)
                        .when(locked, |el| el.opacity(0.55))
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .id("hud-exec-mode-local-first")
                                .flex_1()
                                .h(px(28.0))
                                .rounded(px(7.0))
                                .bg(if !locked && is_local_first {
                                    seg_active_bg
                                } else {
                                    Rgba::default()
                                })
                                .border_1()
                                .border_color(if !locked && is_local_first {
                                    seg_active_border
                                } else {
                                    Rgba::default()
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.5))
                                .font_weight(if !locked && is_local_first {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if !locked && is_local_first {
                                    text_pri
                                } else {
                                    text_mut
                                })
                                .when(!locked, |btn| {
                                    btn.cursor_pointer()
                                        .hover(move |s| {
                                            s.bg(if is_local_first {
                                                seg_active_bg
                                            } else {
                                                control_hover
                                            })
                                        })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                act_local_first(
                                                    this,
                                                    SessionHudAction::SetBotExecutionMode {
                                                        bot_user_id: bot_uid,
                                                        mode: BotExecutionMode::LocalFirst,
                                                    },
                                                    cx,
                                                );
                                            }),
                                        )
                                })
                                .child(if is_zh { "优先本机" } else { "Local-First" }),
                        )
                        .child(
                            div()
                                .id("hud-exec-mode-cloud-only")
                                .flex_1()
                                .h(px(28.0))
                                .rounded(px(7.0))
                                .bg(if locked || is_cloud_only {
                                    seg_active_bg
                                } else {
                                    Rgba::default()
                                })
                                .border_1()
                                .border_color(if locked || is_cloud_only {
                                    seg_active_border
                                } else {
                                    Rgba::default()
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.5))
                                .font_weight(if locked || is_cloud_only {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if locked || is_cloud_only {
                                    text_pri
                                } else {
                                    text_mut
                                })
                                .when(!locked, |btn| {
                                    btn.cursor_pointer()
                                        .hover(move |s| {
                                            s.bg(if is_cloud_only {
                                                seg_active_bg
                                            } else {
                                                control_hover
                                            })
                                        })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                act_cloud_only(
                                                    this,
                                                    SessionHudAction::SetBotExecutionMode {
                                                        bot_user_id: bot_uid,
                                                        mode: BotExecutionMode::CloudOnly,
                                                    },
                                                    cx,
                                                );
                                            }),
                                        )
                                })
                                .child(if is_zh { "仅云端托管" } else { "Cloud-Only" }),
                        ),
                )
                .when(locked, |el| {
                    el.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(if is_dark { 0xFCD34D } else { 0xB45309 }))
                            .child(if is_zh {
                                "此机器人属于标准 Webhook 或平台系统机器人，已锁定为仅云端执行。"
                            } else {
                                "Locked to cloud: standard webhook and platform system bots always run in the cloud."
                            }),
                    )
                }),
        );

    // 6px transparent hover bridge eliminates any dead gap between the pill and popover card.
    // IMPORTANT (GPUI 0.2.2): Keep `.occlude()` on the SAME element as `.on_hover` (NOT on
    // child `card`), because `HitboxBehavior::BlockMouse` stops reverse hit-testing before
    // reaching ancestor hitboxes.
    let hover_zone = div()
        .id("hud-execution-popover-hover-zone")
        .pt(px(6.0))
        .max_w_full()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .flex()
        .flex_col()
        .items_start()
        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            act_hover(this, SessionHudAction::HoverExecutionPopover(*hovered), cx);
        }))
        .child(card);

    if pinned_open {
        div()
            .id("hud-execution-popover-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_start()
            .justify_start()
            .pt(px(top_y))
            .pl(px(12.0))
            .pr(px(12.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    act_dismiss(this, SessionHudAction::DismissExecutionPopover, cx);
                }),
            )
            .child(deferred(hover_zone).with_priority(60))
            .into_any_element()
    } else {
        div()
            .id("hud-execution-popover-hover-layer")
            .absolute()
            .top(px(top_y))
            .left(px(12.0))
            .right(px(12.0))
            .flex()
            .items_start()
            .justify_start()
            .child(deferred(hover_zone).with_priority(60))
            .into_any_element()
    }
}

#[cfg(test)]
mod execution_location_hud_tests {
    use super::*;

    #[std::prelude::v1::test]
    fn execution_location_labels_and_state_change_detection() {
        let mut hud = SessionHudState::new();
        assert!(hud.execution_location.is_none());

        let local_info = ExecutionLocationHudState {
            bot_user_id: 777_000,
            bot_display_name: "Fabushi".to_string(),
            is_local: true,
            mode: BotExecutionMode::LocalFirst,
            locked_to_cloud: false,
            reason: "Running locally on Desktop".to_string(),
            workspace_path: Some("/tmp/local_fabushi/1/workspace".to_string()),
            credential_summary: "Local ChatGPT OAuth".to_string(),
        };
        assert_eq!(local_info.pill_label("zh-CN"), "本机");
        assert_eq!(local_info.pill_label("en-US"), "Local");
        assert_eq!(local_info.surface_title("zh-CN"), "本机进程内执行");
        assert_eq!(local_info.surface_title("en-US"), "Local In-Process Execution");

        assert!(hud.set_execution_location(Some(local_info.clone())));
        assert!(!hud.set_execution_location(Some(local_info)));

        let cloud_info = ExecutionLocationHudState {
            bot_user_id: 777_001,
            bot_display_name: "BotFather".to_string(),
            is_local: false,
            mode: BotExecutionMode::CloudOnly,
            locked_to_cloud: true,
            reason: "Platform system bot".to_string(),
            workspace_path: None,
            credential_summary: "Fabushi Cloud Gateway".to_string(),
        };
        assert_eq!(cloud_info.pill_label("zh-CN"), "云端");
        assert_eq!(cloud_info.pill_label("en-US"), "Cloud");
        assert!(hud.set_execution_location(Some(cloud_info)));
        assert!(hud.set_execution_location(None));
    }
}
