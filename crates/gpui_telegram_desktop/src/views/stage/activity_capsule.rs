//! Running-Work Activity Capsule & Isolated 1-Second Clock Cell (`OC-F32`).
//!
//! Backed by `opencode_core::{SessionRunState, LiveActivity, CodeModeFlattener}`:
//! - Single coherent prioritized tail label (`Preparing > WaitingUser > Retrying > Thinking
//!   > WaitingShell > WaitingScript > WaitingSubagents > Working`)
//! - Strict `SessionRunState::Stopping` freeze so late packets never resurrect `Running`
//!   or `can_background()`
//! - Isolated 1-second GPUI clock entity (`ActivityClockEntity`) that ticks tabular elapsed
//!   figures (`MM:SS`) locally and stops immediately when idle — never triggering full
//!   conversation stage repaints
//! - Hover-to-stop button and `Ctrl+B` safe background detach guard
//! - Integrated `CodeModeFlattener` repeat-collapsed tool rows / script summary

use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::*;
use opencode_core::{
    CodeModeFlattener, ExecuteScriptPart, FlattenedExecute, InnerToolStatus, LiveActivity,
    RunEvent, RunSignals, SessionRunState, derive_live_activity,
};

use crate::theme::TdesktopThemePalette;

/// Standalone isolated 1-second clock cell for tabular elapsed figures (`MM:SS`).
///
/// Stops automatically whenever `is_active == false` / `active_count == 0`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivityClockCell {
    pub started_at_ms: Option<u64>,
    pub elapsed_sec: u64,
    pub running: bool,
    pub tick_generation: u64,
}

impl ActivityClockCell {
    pub fn start(&mut self, now_ms: u64) {
        if !self.running || self.started_at_ms.is_none() {
            self.started_at_ms = Some(now_ms);
            self.elapsed_sec = 0;
            self.running = true;
            self.tick_generation = self.tick_generation.wrapping_add(1);
        }
    }

    /// Advances the isolated 1-second clock cell; stops cleanly when work is idle.
    pub fn tick_1s(&mut self, now_ms: u64, is_active: bool) -> bool {
        if !is_active {
            self.stop();
            return false;
        }
        let start = self.started_at_ms.get_or_insert(now_ms);
        self.elapsed_sec = now_ms.saturating_sub(*start) / 1000;
        self.running = true;
        true
    }

    pub fn stop(&mut self) {
        self.running = false;
        self.started_at_ms = None;
        self.elapsed_sec = 0;
        self.tick_generation = self.tick_generation.wrapping_add(1);
    }

    /// Formats elapsed seconds using fixed-width tabular digits (`MM:SS`).
    pub fn format_tabular_elapsed(&self) -> String {
        let mins = self.elapsed_sec / 60;
        let secs = self.elapsed_sec % 60;
        format!("{mins:02}:{secs:02}")
    }
}

/// Isolated GPUI `Render` entity holding ONLY the 1-second tabular clock cell.
///
/// The 1-second timer updates and calls `cx.notify()` strictly on this leaf entity so
/// ticking the clock never repaints the parent transcript timeline.
pub struct ActivityClockEntity {
    pub clock: ActivityClockCell,
    pub is_active: bool,
    pub is_dark: bool,
    pub text_color_hex: u32,
}

impl ActivityClockEntity {
    pub fn new(is_dark: bool, text_color_hex: u32) -> Self {
        Self {
            clock: ActivityClockCell::default(),
            is_active: false,
            is_dark,
            text_color_hex,
        }
    }

    pub fn sync_activity(&mut self, active: bool, now_ms: u64, cx: &mut Context<Self>) {
        if active {
            let was_running = self.clock.running;
            self.is_active = true;
            self.clock.start(now_ms);
            if !was_running {
                self.spawn_isolated_1s_clock(cx);
            }
        } else {
            self.is_active = false;
            self.clock.stop();
        }
        cx.notify();
    }

    fn spawn_isolated_1s_clock(&mut self, cx: &mut Context<Self>) {
        let tick_gen = self.clock.tick_generation;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                app.background_executor()
                    .timer(Duration::from_secs(1))
                    .await;
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let keep_running = weak
                    .update(app, |this, cx| {
                        if !this.is_active || this.clock.tick_generation != tick_gen {
                            this.clock.stop();
                            return false;
                        }
                        let still_on = this.clock.tick_1s(now_ms, this.is_active);
                        cx.notify();
                        still_on
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
            }
        })
        .detach();
    }
}

impl Render for ActivityClockEntity {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("activity-capsule-clock-cell")
            .font_family("monospace")
            .text_size(px(11.5))
            .text_color(rgb(self.text_color_hex))
            .child(self.clock.format_tabular_elapsed())
    }
}

/// Interactive actions emitted by the Running-Work Activity Capsule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityCapsuleAction {
    HoverChanged(bool),
    RequestStop,
    BackgroundDetach,
}

/// Authoritative state for the Running-Work Activity Capsule.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivityCapsuleState {
    pub run_state: SessionRunState,
    pub signals: RunSignals,
    pub clock: ActivityClockCell,
    pub hovered: bool,
    pub backgrounded_count: usize,
    pub flattened_code_mode: Option<FlattenedExecute>,
}

impl ActivityCapsuleState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when the session is actively running or stopping.
    pub fn is_active(&self) -> bool {
        self.run_state.is_active()
    }

    /// Returns `true` when frozen in [`SessionRunState::Stopping`].
    pub fn is_stopping(&self) -> bool {
        self.run_state.is_stopping()
    }

    /// Total active blocking tool/subagent/shell units tracked in this capsule.
    pub fn active_count(&self) -> usize {
        self.signals
            .active_shells
            .saturating_add(self.signals.active_scripts)
            .saturating_add(self.signals.active_subagents)
    }

    /// Returns `true` when no work is active and the 1-second clock must remain stopped.
    pub fn is_empty(&self) -> bool {
        !self.is_active() && self.active_count() == 0
    }

    /// Returns `true` iff `Ctrl+B` background detach is permitted by [`SessionRunState`].
    pub fn can_background(&self) -> bool {
        self.run_state.can_background()
    }

    /// Applies an authoritative [`RunEvent`], preserving the `SessionRunState::Stopping` freeze.
    pub fn apply_run_event(&mut self, event: RunEvent, now_ms: u64) -> bool {
        let was_stopping = self.is_stopping();
        match &event {
            RunEvent::TurnStarted { signals } | RunEvent::ActivityUpdated { signals } => {
                if !was_stopping {
                    self.signals = signals.clone();
                }
            }
            RunEvent::TurnFinished { .. } | RunEvent::Reset => {
                self.signals = RunSignals::default();
                self.hovered = false;
            }
            RunEvent::StopRequested { .. } => {}
        }

        let changed = self.run_state.transition(event);
        if self.is_active() {
            self.clock.start(now_ms);
        } else {
            self.clock.stop();
        }
        changed
    }

    /// Requests stop, freezing state in [`SessionRunState::Stopping`] so late packets cannot
    /// resurrect `Running` or `can_background()`.
    pub fn request_stop(&mut self, now_ms: u64) -> bool {
        self.apply_run_event(RunEvent::StopRequested { now_ms }, now_ms)
    }

    /// Safe `Ctrl+B` background detach handler: strict no-op when idle or stopping.
    pub fn try_background_detach(&mut self) -> bool {
        if !self.can_background() {
            return false;
        }
        let detach_count = self.active_count().max(1);
        self.backgrounded_count = self.backgrounded_count.saturating_add(detach_count);
        self.signals.active_shells = 0;
        self.signals.active_scripts = 0;
        self.signals.active_subagents = 0;
        let next = derive_live_activity(&self.signals);
        self.run_state = SessionRunState::Running(next);
        true
    }

    /// Flattens a Code Mode `execute` script part via [`CodeModeFlattener::flatten`].
    pub fn update_code_mode_script(&mut self, part: &ExecuteScriptPart) {
        self.flattened_code_mode = Some(CodeModeFlattener::flatten(part));
    }

    /// Returns the single coherent tail label following `opencode_core` priority:
    /// `Preparing > WaitingUser > Retrying > Thinking > WaitingShell > WaitingScript > WaitingSubagents > Working`.
    pub fn coherent_tail_label(&self, now_ms: u64) -> Option<String> {
        match &self.run_state {
            SessionRunState::Idle => None,
            SessionRunState::Stopping { .. } => Some("Stopping…".to_string()),
            SessionRunState::Interrupted { .. } => Some("Interrupted".to_string()),
            SessionRunState::Running(activity) => Some(match activity {
                LiveActivity::Preparing => "Preparing turn…".to_string(),
                LiveActivity::WaitingUser => "Waiting for your input".to_string(),
                LiveActivity::Retrying {
                    attempt,
                    retry_at_ms,
                    message,
                } => {
                    let wait_sec = retry_at_ms.saturating_sub(now_ms).div_ceil(1000);
                    if message.trim().is_empty() {
                        format!("Retrying #{attempt} in {wait_sec}s")
                    } else {
                        format!("Retrying #{attempt} in {wait_sec}s · {message}")
                    }
                }
                LiveActivity::Thinking => "Thinking…".to_string(),
                LiveActivity::WaitingShell { count } => {
                    if *count == 1 {
                        "Running 1 shell".to_string()
                    } else {
                        format!("Running {count} shells")
                    }
                }
                LiveActivity::WaitingScript { count } => {
                    if *count == 1 {
                        "Running 1 script".to_string()
                    } else {
                        format!("Running {count} scripts")
                    }
                }
                LiveActivity::WaitingSubagents { count } => {
                    if *count == 1 {
                        "Waiting on 1 subagent".to_string()
                    } else {
                        format!("Waiting on {count} subagents")
                    }
                }
                LiveActivity::Working => "Working…".to_string(),
            }),
        }
    }

    /// Compact tabular counts readout for active subagents, shells, and scripts.
    pub fn work_counts_label(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.signals.active_subagents > 0 {
            parts.push(format!("{} subagent", self.signals.active_subagents));
        }
        if self.signals.active_shells > 0 {
            parts.push(format!("{} shell", self.signals.active_shells));
        }
        if self.signals.active_scripts > 0 {
            parts.push(format!("{} script", self.signals.active_scripts));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" · "))
        }
    }
}

/// Renders the Running-Work Activity Capsule with isolated 1-second tabular clock cell,
/// hover-to-stop button, `Ctrl+B` background detach pill, and flattened Code Mode rows.
#[allow(clippy::too_many_arguments)]
pub fn render_activity_capsule<V: 'static>(
    state: &ActivityCapsuleState,
    clock_entity: Option<&Entity<ActivityClockEntity>>,
    now_ms: u64,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, ActivityCapsuleAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let Some(tail_label) = state.coherent_tail_label(now_ms) else {
        return div().into_any_element();
    };

    let is_dark = palette.mode.is_dark();
    let is_zh = lang_id.starts_with("zh");
    let bg = if is_dark { rgb(0x1C1D22) } else { rgb(0xF3F4F6) };
    let border = TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.55);
    let accent = rgb(palette.accent);
    let danger = rgb(if is_dark { 0xF87171 } else { 0xDC2626 });
    let danger_bg = TdesktopThemePalette::rgba_with_alpha(0xEF4444, 0.16);
    let muted = rgb(palette.text_secondary);

    let can_stop = state.is_active() && !state.is_stopping();
    let can_bg = state.can_background();
    let counts_label = state.work_counts_label();

    let on_hover_act = on_action.clone();
    let on_stop_act = on_action.clone();
    let on_bg_act = on_action;

    let clock_view: AnyElement = if let Some(entity) = clock_entity {
        entity.clone().into_any_element()
    } else {
        div()
            .font_family("monospace")
            .text_size(px(11.5))
            .text_color(muted)
            .child(state.clock.format_tabular_elapsed())
            .into_any_element()
    };

    let mut capsule = div()
        .id("stage-running-activity-capsule")
        .w_full()
        .px(px(12.0))
        .py(px(7.0))
        .rounded(px(10.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .flex_col()
        .gap(px(5.0))
        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            on_hover_act(this, ActivityCapsuleAction::HoverChanged(*hovered), cx);
        }))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .min_w(px(0.0))
                        .child(
                            div()
                                .w(px(7.0))
                                .h(px(7.0))
                                .rounded_full()
                                .bg(if state.is_stopping() {
                                    rgb(0xF59E0B)
                                } else {
                                    accent
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.text_primary))
                                .truncate()
                                .child(tail_label),
                        )
                        .when_some(counts_label, |el, counts| {
                            el.child(
                                div()
                                    .font_family("monospace")
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(px(999.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.14))
                                    .text_size(px(10.5))
                                    .text_color(accent)
                                    .child(counts),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .flex_shrink_0()
                        .child(clock_view)
                        .when(can_bg, |el| {
                            el.child(
                                div()
                                    .id("activity-capsule-background-btn")
                                    .px(px(7.0))
                                    .py(px(2.5))
                                    .rounded(px(6.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(
                                        palette.border_fg,
                                        0.30,
                                    ))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        on_bg_act(this, ActivityCapsuleAction::BackgroundDetach, cx);
                                    }))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(palette.text_primary))
                                    .child(if is_zh {
                                        "后台运行 (Ctrl+B)"
                                    } else {
                                        "Background (Ctrl+B)"
                                    }),
                            )
                        })
                        .when(can_stop, |el| {
                            let stop_label = if state.hovered {
                                if is_zh { "停止" } else { "Stop" }
                            } else if is_zh {
                                "运行中"
                            } else {
                                "Stop"
                            };
                            el.child(
                                div()
                                    .id("activity-capsule-stop-btn")
                                    .px(px(7.0))
                                    .py(px(2.5))
                                    .rounded(px(6.0))
                                    .bg(danger_bg)
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        on_stop_act(this, ActivityCapsuleAction::RequestStop, cx);
                                    }))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(danger)
                                    .child(stop_label),
                            )
                        }),
                ),
        );

    if let Some(flattened) = &state.flattened_code_mode {
        capsule = capsule.child(render_code_mode_summary(flattened, palette));
    }

    capsule.into_any_element()
}

fn render_code_mode_summary(
    flattened: &FlattenedExecute,
    palette: &TdesktopThemePalette,
) -> Div {
    let muted = rgb(palette.text_secondary);
    let text_primary = rgb(palette.text_primary);
    let border = TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.35);

    match flattened {
        FlattenedExecute::Flattened { rows, runtime_error } => {
            let mut list = div()
                .w_full()
                .pt(px(4.0))
                .border_t_1()
                .border_color(border)
                .flex()
                .flex_col()
                .gap(px(2.5));
            for row in rows {
                let status_dot = match row.status {
                    InnerToolStatus::Completed => rgb(0x22C55E),
                    InnerToolStatus::Errored => rgb(0xEF4444),
                    InnerToolStatus::Stopped => rgb(0xF59E0B),
                    InnerToolStatus::Running | InnerToolStatus::Pending => rgb(palette.accent),
                };
                let repeat_suffix = if row.repeat_count > 1 {
                    format!(" ×{}", row.repeat_count)
                } else {
                    String::new()
                };
                list = list.child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .text_size(px(11.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .min_w(px(0.0))
                                .child(div().w(px(5.0)).h(px(5.0)).rounded_full().bg(status_dot))
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_primary)
                                        .child(format!("{}{repeat_suffix}", row.tool_name)),
                                )
                                .child(
                                    div()
                                        .text_color(muted)
                                        .truncate()
                                        .child(row.args_summary.clone()),
                                ),
                        ),
                );
            }
            if let Some(err) = runtime_error {
                list = list.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(0xEF4444))
                        .child(err.clone()),
                );
            }
            list
        }
        FlattenedExecute::ScriptCard {
            total_calls,
            is_streaming,
            runtime_error,
        } => div()
            .w_full()
            .pt(px(4.0))
            .border_t_1()
            .border_color(border)
            .flex()
            .items_center()
            .justify_between()
            .text_size(px(11.0))
            .child(
                div()
                    .font_family("monospace")
                    .text_color(text_primary)
                    .child(format!(
                        "Script batch · {total_calls} calls{}",
                        if *is_streaming { " (streaming)" } else { "" }
                    )),
            )
            .when_some(runtime_error.as_ref(), |el, err| {
                el.child(div().text_color(rgb(0xEF4444)).child(err.clone()))
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencode_core::{InnerToolCall, RetryInfo};

    #[std::prelude::v1::test]
    fn activity_capsule_stopping_freeze_and_retry_precedence() {
        let mut cap = ActivityCapsuleState::new();
        assert!(cap.is_empty());
        assert!(!cap.try_background_detach());

        cap.apply_run_event(
            RunEvent::TurnStarted {
                signals: RunSignals {
                    thinking: true,
                    retry: Some(RetryInfo {
                        attempt: 2,
                        retry_at_ms: 5_000,
                        message: "rate limited".to_string(),
                    }),
                    active_shells: 1,
                    active_subagents: 2,
                    ..RunSignals::default()
                },
            },
            1_000,
        );
        let label = cap.coherent_tail_label(1_000).expect("active label");
        assert!(label.contains("Retrying #2"));
        assert!(!cap.can_background());

        cap.apply_run_event(
            RunEvent::ActivityUpdated {
                signals: RunSignals {
                    active_shells: 2,
                    active_subagents: 1,
                    ..RunSignals::default()
                },
            },
            2_000,
        );
        assert!(cap.can_background());
        assert_eq!(cap.work_counts_label().as_deref(), Some("1 subagent · 2 shell"));

        // Freeze in Stopping: late packets MUST NOT resurrect Running or can_background().
        assert!(cap.request_stop(3_000));
        assert!(cap.is_stopping());
        assert!(!cap.can_background());
        assert!(!cap.try_background_detach());
        cap.apply_run_event(
            RunEvent::ActivityUpdated {
                signals: RunSignals {
                    active_shells: 4,
                    ..RunSignals::default()
                },
            },
            3_500,
        );
        assert!(cap.is_stopping());
        assert!(!cap.can_background());

        cap.apply_run_event(
            RunEvent::TurnFinished {
                interrupted: true,
                now_ms: 4_000,
            },
            4_000,
        );
        assert!(!cap.is_active());
        assert!(!cap.clock.running);
    }

    #[std::prelude::v1::test]
    fn activity_capsule_clock_tabular_and_code_mode_flattener() {
        let mut clock = ActivityClockCell::default();
        clock.start(1_000);
        assert!(clock.tick_1s(66_000, true));
        assert_eq!(clock.format_tabular_elapsed(), "01:05");
        assert!(!clock.tick_1s(67_000, false));
        assert!(!clock.running);

        let mut cap = ActivityCapsuleState::new();
        cap.update_code_mode_script(&ExecuteScriptPart {
            is_streaming: false,
            tool_calls: vec![
                InnerToolCall {
                    id: "c1".into(),
                    tool_name: "read".into(),
                    args_summary: "Cargo.toml".into(),
                    status: InnerToolStatus::Completed,
                    output_preview: None,
                },
                InnerToolCall {
                    id: "c2".into(),
                    tool_name: "read".into(),
                    args_summary: "Cargo.toml".into(),
                    status: InnerToolStatus::Completed,
                    output_preview: None,
                },
            ],
            images: Vec::new(),
            runtime_error: None,
        });
        assert!(matches!(
            cap.flattened_code_mode,
            Some(FlattenedExecute::Flattened { ref rows, .. }) if rows.len() == 1 && rows[0].repeat_count == 2
        ));
    }
}
