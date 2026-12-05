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

use crate::theme::TdesktopThemePalette;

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

/// Interactive intents emitted when clicking pills on the Session HUD.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionHudAction {
    CycleAgentMode,
    OpenModelPicker,
    OpenContextPopover,
    OpenUsageQuota,
    OpenLspDiagnostics,
    OpenReviewPanel,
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
        }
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
    let bar_bg = if is_dark { rgb(0x161618) } else { rgb(0xF5F6F8) };
    let border = ob.border_hairline();
    let pill_bg = TdesktopThemePalette::rgba_with_alpha(palette.border_fg, if is_dark { 0.24 } else { 0.20 });
    let text_primary = rgb(palette.text_primary);
    let text_muted = rgb(palette.text_secondary);

    let (mode_bg, mode_fg) = mode_badge_colors(state.agent_mode, is_dark);
    let mode_label = state.agent_mode_label();
    let model_text = if state.model_label.trim().is_empty() {
        if is_zh { "默认模型".to_string() } else { "Default Model".to_string() }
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
    let act_ctx = on_action.clone();
    let act_quota = on_action.clone();
    let act_lsp = on_action;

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
                        .child(div().text_size(px(10.5)).text_color(text_muted).child(run_label)),
                ),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn session_hud_computes_turn_tps_modes_context_cost_quota_and_lsp() {
        let mut hud = SessionHudState::new();
        hud.set_model("fabushi", "claude-sonnet-4");
        assert_eq!(hud.agent_mode, AgentMode::Build);
        assert_eq!(hud.cycle_agent_mode(false), AgentMode::Plan);
        assert_eq!(hud.cycle_agent_mode(false), AgentMode::Explore);
        assert_eq!(hud.cycle_agent_mode(true), AgentMode::Plan);

        hud.update_context(50_000, 200_000);
        assert_eq!(hud.formatted_context_pct(), "25%");

        let tps = hud.record_step_timings(vec![
            StepTiming {
                output_tokens: 150,
                first_token_ms: Some(2_000),
                streamed_ms: Some(5_000),
                finished: true,
            },
            StepTiming {
                output_tokens: 100,
                first_token_ms: Some(9_000),
                streamed_ms: Some(11_000),
                finished: true,
            },
        ]);
        assert!(tps.is_some_and(|v| (v - 50.0).abs() < 0.01));
        assert_eq!(hud.formatted_tps(), "50.0 tok/s");

        hud.set_cost_usd(0.0345);
        assert_eq!(hud.formatted_cost(), "$0.0345");
        hud.set_quota(Some(QuotaPillState {
            label: "Allowance".to_string(),
            remaining_pct: 78.0,
            is_limited: false,
            plan_tier: "Fabushi Go".to_string(),
        }));
        hud.set_lsp_diagnostics(2, 1, Some("rust-analyzer".to_string()));
        assert_eq!(hud.lsp_diagnostics.badge_text(), "LSP 2E 1W");
        hud.sync_run_state(SessionRunState::Running(LiveActivity::Thinking));
        assert_eq!(hud.run_state_badge(), ("Thinking", true));
    }
}
