//! OpenBot-aligned Context Utilization Ring, Popover, Compaction Notice & Timeline Marker.
//!
//! Mirrors upstream OpenBot's `ContextUsage.tsx`, `context-usage.css`, and `context-usage-v1.ts`:
//! - Composer radial progress ring (`quiet` / `normal` / `warning` / `danger` / animated `compacting`),
//! - Context popover with `80%` threshold tick marker, locale-aware compact token formatting
//!   (`3.1万 / 47.5万 个 token` / `31K of 475K tokens`), collapsible 7-category occupancy breakdown,
//!   auto-compaction & last-compaction summary, and `立即压缩` (`Compact now`) + `新对话` (`New chat`) actions,
//! - Composer compaction status banner (`ComposerCompactionNotice`) with OpenBot's exponential
//!   progress curve (`0.95 * (1 - exp(-2.5 * elapsed / expected))`) and slow-mode `M:SS` fallback,
//! - Inline conversation timeline marker (`ContextCompactionMarker`).

use std::f32::consts::PI;

use crate::i18n::tr_str;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_agent::{
    ContextCategory, ContextCompactionReason, ContextCompactionSnapshot, ContextCompactionStatus,
    SessionContextState,
};
use serde::{Deserialize, Serialize};

use crate::theme::TdesktopThemePalette;
use crate::views::stage::openbot_stage_chrome::{openbot_stage_icon, OpenBotStageIcon};

pub const DEFAULT_COMPACTION_EXPECTED_MS: u64 = 30_000;
pub const COMPACTION_DONE_HOLD_MS: u64 = 2_000;
pub const COMPACTION_SLOW_FACTOR: u64 = 2;

/// Semantic visual severity level mirroring OpenBot `meterLevel(usage)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMeterLevel {
    Quiet,
    Normal,
    Warning,
    Danger,
}

/// UI-facing context utilization & compaction state for a chat/session.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextUsageViewModel {
    pub session_id: String,
    pub model: String,
    pub used_tokens: u64,
    pub window_tokens: u64,
    pub auto_compact_at: Option<f32>,
    pub native_managed: bool,
    pub estimated: bool,
    pub compacting: bool,
    pub compaction_id: Option<String>,
    pub compaction_started_at_ms: Option<u64>,
    pub compaction_finished_at_ms: Option<u64>,
    pub compaction_expected_ms: Option<u64>,
    pub compaction_status: Option<ContextCompactionStatus>,
    pub compaction_reason: Option<ContextCompactionReason>,
    pub last_compaction: Option<(u64, u64)>,
    pub categories: Vec<(ContextCategory, u64)>,
    pub auto_compact_paused: bool,
    pub auto_compact_pause_reason: Option<String>,
    pub manual_error: Option<String>,
}

impl Default for ContextUsageViewModel {
    fn default() -> Self {
        Self {
            session_id: String::new(),
            model: String::new(),
            used_tokens: 0,
            window_tokens: 128_000,
            auto_compact_at: Some(0.80),
            native_managed: false,
            estimated: false,
            compacting: false,
            compaction_id: None,
            compaction_started_at_ms: None,
            compaction_finished_at_ms: None,
            compaction_expected_ms: None,
            compaction_status: None,
            compaction_reason: None,
            last_compaction: None,
            categories: Vec::new(),
            auto_compact_paused: false,
            auto_compact_pause_reason: None,
            manual_error: None,
        }
    }
}

impl ContextUsageViewModel {
    pub fn from_session_state(state: &SessionContextState) -> Self {
        let compaction = state.compaction.as_ref();
        let compacting =
            compaction.is_some_and(|c| c.status == ContextCompactionStatus::Running);
        let last_compaction = compaction.and_then(|c| {
            if c.status == ContextCompactionStatus::Completed {
                Some((c.before_tokens?, c.after_tokens?))
            } else {
                None
            }
        });
        let started_ms = compaction.and_then(|c| u64::try_from(c.started_at_ms.max(0)).ok());
        let finished_ms = compaction.and_then(|c| {
            if c.status == ContextCompactionStatus::Completed
                || c.status == ContextCompactionStatus::Failed
            {
                started_ms.or_else(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .ok()
                        .map(|d| d.as_millis() as u64)
                })
            } else {
                None
            }
        });
        Self {
            session_id: state.session_id.clone(),
            model: state.model.clone(),
            used_tokens: state.usage.used_tokens,
            window_tokens: state.usage.window_tokens.max(1),
            auto_compact_at: state.usage.auto_compact_at,
            native_managed: state.usage.native_managed,
            estimated: state.usage.estimated,
            compacting,
            compaction_id: compaction.map(|c| c.id.clone()),
            compaction_started_at_ms: started_ms,
            compaction_finished_at_ms: finished_ms,
            compaction_expected_ms: compaction.and_then(|c| c.expected_ms),
            compaction_status: compaction.map(|c| c.status),
            compaction_reason: compaction.and_then(|c| c.reason),
            last_compaction,
            categories: state
                .usage
                .categories
                .iter()
                .filter(|row| row.tokens > 0)
                .map(|row| (row.category, row.tokens))
                .collect(),
            auto_compact_paused: state.auto_compact_paused,
            auto_compact_pause_reason: state.auto_compact_pause_reason.clone(),
            manual_error: None,
        }
    }

    pub fn apply_compaction_snapshot(&mut self, snap: &ContextCompactionSnapshot) {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        self.compacting = snap.status == ContextCompactionStatus::Running;
        self.compaction_id = Some(snap.id.clone());
        self.compaction_started_at_ms = u64::try_from(snap.started_at_ms.max(0)).ok();
        if snap.expected_ms.is_some() {
            self.compaction_expected_ms = snap.expected_ms;
        }
        self.compaction_status = Some(snap.status);
        self.compaction_reason = snap.reason;
        if snap.status == ContextCompactionStatus::Running {
            self.compaction_finished_at_ms = None;
        } else if snap.status == ContextCompactionStatus::Completed {
            self.compaction_finished_at_ms = Some(now_ms);
            if let (Some(before), Some(after)) = (snap.before_tokens, snap.after_tokens) {
                self.last_compaction = Some((before, after));
                self.used_tokens = after;
            }
            self.manual_error = None;
        } else if snap.status == ContextCompactionStatus::Failed {
            self.compaction_finished_at_ms = Some(now_ms);
            self.manual_error = snap.error_message.clone();
        }
    }

    /// Fraction of the model context window currently occupied, clamped to `[0.0, 1.0]`.
    pub fn used_share(&self) -> f32 {
        if self.window_tokens == 0 {
            0.0
        } else {
            ((self.used_tokens as f64) / (self.window_tokens as f64)).clamp(0.0, 1.0) as f32
        }
    }

    /// Rounded whole-percent display value (`0..=100`).
    pub fn used_percent_rounded(&self) -> u32 {
        ((self.used_share() as f64) * 100.0).round().clamp(0.0, 100.0) as u32
    }

    /// Computes OpenBot's exact 4-tier visual severity level (`meterLevel`).
    pub fn meter_level(&self) -> ContextMeterLevel {
        let share = self.used_share();
        if (!self.native_managed && self.auto_compact_at.is_none() && share >= 0.90)
            || (self.auto_compact_paused && share >= 0.90)
        {
            return ContextMeterLevel::Danger;
        }
        let warn_at = self.auto_compact_at.unwrap_or(0.90) - 0.10;
        if share >= warn_at {
            return ContextMeterLevel::Warning;
        }
        if share < 0.50 {
            ContextMeterLevel::Quiet
        } else {
            ContextMeterLevel::Normal
        }
    }

    pub fn can_compact_now(&self) -> bool {
        !self.compacting && self.auto_compact_at.is_some() && self.used_tokens > 0
    }
}

/// Inline chat timeline compaction marker payload stored on `MessageContent::ContextCompactionMarker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextCompactionMarkerModel {
    pub compaction_id: String,
    pub status: ContextCompactionStatus,
    pub before_tokens: Option<u64>,
    pub after_tokens: Option<u64>,
    pub reason: Option<ContextCompactionReason>,
}

impl ContextCompactionMarkerModel {
    pub fn from_snapshot(snap: &ContextCompactionSnapshot) -> Self {
        Self {
            compaction_id: snap.id.clone(),
            status: snap.status,
            before_tokens: snap.before_tokens,
            after_tokens: snap.after_tokens,
            reason: snap.reason,
        }
    }

    pub fn summary_text(&self, is_zh: bool) -> String {
        let base = compaction_status_label(self.status, self.reason, is_zh);
        if let (Some(before), Some(after)) = (self.before_tokens, self.after_tokens) {
            let b = format_compact_tokens(before, is_zh);
            let a = format_compact_tokens(after, is_zh);
            if is_zh {
                format!("{base} · {b} → {a} 个 token")
            } else {
                format!("{base} · {b} → {a} tokens")
            }
        } else {
            base.to_string()
        }
    }
}

/// Actions emitted by the OpenBot Context Usage Popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextPopoverUiAction {
    Dismiss,
    ToggleBreakdown,
    CompactNow,
    StartNewChat,
}

/// Locale-aware compact token formatter matching OpenBot's `Intl.NumberFormat(..., { notation: "compact", maximumFractionDigits: 1 })`.
///
/// Examples:
/// - `zh`: `31_000 -> "3.1万"`, `475_000 -> "47.5万"`, `200_000 -> "20万"`, `8_420 -> "8,420"`
/// - `en`: `31_000 -> "31K"`, `475_000 -> "475K"`, `1_048_576 -> "1M"`, `850 -> "850"`
pub fn format_compact_tokens(tokens: u64, is_zh: bool) -> String {
    fn format_one_decimal(value: f64, suffix: &str) -> String {
        let rounded_tenths = (value * 10.0).round() as u64;
        let whole = rounded_tenths / 10;
        let frac = rounded_tenths % 10;
        if frac == 0 {
            format!("{whole}{suffix}")
        } else {
            format!("{whole}.{frac}{suffix}")
        }
    }

    fn format_grouped_int(n: u64) -> String {
        let s = n.to_string();
        let bytes = s.as_bytes();
        let mut out = String::with_capacity(s.len() + s.len() / 3);
        for (i, &b) in bytes.iter().enumerate() {
            if i > 0 && (bytes.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(b as char);
        }
        out
    }

    if is_zh {
        if tokens >= 100_000_000 {
            format_one_decimal((tokens as f64) / 100_000_000.0, "亿")
        } else if tokens >= 10_000 {
            format_one_decimal((tokens as f64) / 10_000.0, "万")
        } else {
            format_grouped_int(tokens)
        }
    } else if tokens >= 1_000_000_000 {
        format_one_decimal((tokens as f64) / 1_000_000_000.0, "B")
    } else if tokens >= 1_000_000 {
        format_one_decimal((tokens as f64) / 1_000_000.0, "M")
    } else if tokens >= 1_000 {
        format_one_decimal((tokens as f64) / 1_000.0, "K")
    } else {
        tokens.to_string()
    }
}

/// Computes OpenBot's exponential compaction progress estimate (`0.95 * (1 - exp(-2.5 * elapsed / expected))`).
pub fn estimated_compaction_fraction(elapsed_ms: u64, expected_ms: u64) -> f64 {
    let expected = expected_ms.max(1) as f64;
    let elapsed = elapsed_ms as f64;
    0.95 * (1.0 - (-2.5 * elapsed / expected).exp())
}

/// Formats OpenBot's compaction notice right-hand progress indicator (`42%`, `100%`, or `1:05` when slow).
pub fn format_compaction_progress(
    status: ContextCompactionStatus,
    elapsed_ms: u64,
    expected_ms: Option<u64>,
) -> String {
    if status == ContextCompactionStatus::Completed {
        return "100%".to_string();
    }
    let exp = expected_ms.unwrap_or(DEFAULT_COMPACTION_EXPECTED_MS).max(1);
    if elapsed_ms > COMPACTION_SLOW_FACTOR.saturating_mul(exp) {
        let secs = elapsed_ms / 1000;
        return format!("{}:{:02}", secs / 60, secs % 60);
    }
    let pct = (estimated_compaction_fraction(elapsed_ms, exp) * 100.0)
        .floor()
        .clamp(0.0, 95.0) as u32;
    format!("{pct}%")
}

pub fn compaction_status_label(
    status: ContextCompactionStatus,
    reason: Option<ContextCompactionReason>,
    is_zh: bool,
) -> &'static str {
    let cache_expiry = reason == Some(ContextCompactionReason::CacheExpiry);
    match (status, cache_expiry, is_zh) {
        (ContextCompactionStatus::Running, true, true) => "正在提示缓存过期前压缩上下文",
        (ContextCompactionStatus::Running, true, false) => {
            "Compacting context before the prompt cache expires"
        }
        (ContextCompactionStatus::Running, false, true) => "正在压缩上下文",
        (ContextCompactionStatus::Running, false, false) => "Compacting context",
        (ContextCompactionStatus::Completed, true, true) => "已在提示缓存过期前压缩上下文",
        (ContextCompactionStatus::Completed, true, false) => {
            "Context compacted before the prompt cache expired"
        }
        (ContextCompactionStatus::Completed, false, true) => "上下文已压缩",
        (ContextCompactionStatus::Completed, false, false) => "Context compacted",
        (ContextCompactionStatus::Failed, _, true) => "无法压缩上下文",
        (ContextCompactionStatus::Failed, _, false) => "Could not compact context",
    }
}

pub fn category_display_label(category: ContextCategory, is_zh: bool) -> &'static str {
    match (category, is_zh) {
        (ContextCategory::SystemPrompt, true) => "系统提示词",
        (ContextCategory::SystemPrompt, false) => "System prompt",
        (ContextCategory::MemoryFiles, true) => "记忆文件",
        (ContextCategory::MemoryFiles, false) => "Memory files",
        (ContextCategory::Tools, true) => "工具",
        (ContextCategory::Tools, false) => "Tools",
        (ContextCategory::Skills, true) => "技能与子助手",
        (ContextCategory::Skills, false) => "Skills and subagents",
        (ContextCategory::ToolResults, true) => "工具调用与结果",
        (ContextCategory::ToolResults, false) => "Tool calls and results",
        (ContextCategory::Messages, true) => "消息",
        (ContextCategory::Messages, false) => "Messages",
        (ContextCategory::Other, true) => "其他",
        (ContextCategory::Other, false) => "Other",
    }
}

fn category_swatch_color(category: ContextCategory, palette: &TdesktopThemePalette) -> Rgba {
    let ob = palette.openbot_palette();
    let is_dark = palette.mode.is_dark();
    match category {
        ContextCategory::SystemPrompt => rgb(if is_dark { 0x60A5FA } else { 0x2563EB }),
        ContextCategory::MemoryFiles => rgb(if is_dark { 0xA78BFA } else { 0x7C3AED }),
        ContextCategory::Tools => rgb(if is_dark { 0xF59E0B } else { 0xD97706 }),
        ContextCategory::Skills => rgb(if is_dark { 0x34D399 } else { 0x059669 }),
        ContextCategory::ToolResults => rgb(if is_dark { 0xF472B6 } else { 0xDB2777 }),
        ContextCategory::Messages => ob.text_secondary(),
        ContextCategory::Other => ob.text_dim(),
    }
}

fn ring_colors(
    usage: &ContextUsageViewModel,
    palette: &TdesktopThemePalette,
) -> (Rgba, Rgba) {
    let ob = palette.openbot_palette();
    let is_dark = palette.mode.is_dark();
    let track = if is_dark {
        TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.16)
    } else {
        TdesktopThemePalette::rgba_with_alpha(0x141414, 0.14)
    };
    let indicator = if usage.compacting {
        ob.warning()
    } else {
        match usage.meter_level() {
            ContextMeterLevel::Quiet => ob.text_dim(),
            ContextMeterLevel::Normal => ob.text_secondary(),
            ContextMeterLevel::Warning => ob.warning(),
            ContextMeterLevel::Danger => ob.danger(),
        }
    };
    (track, indicator)
}

/// Paints OpenBot's crisp `RadialProgress` vector ring using GPUI `canvas` + `PathBuilder::stroke`.
pub fn paint_context_radial_ring(
    size_px: f32,
    share: f32,
    compacting: bool,
    spin_phase_rad: f32,
    track_color: Rgba,
    indicator_color: Rgba,
) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let cx = f32::from(bounds.origin.x) + f32::from(bounds.size.width) * 0.5;
            let cy = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
            let stroke_w = (size_px * 0.125).clamp(1.6, 2.6);
            let r = (size_px * 0.5 - stroke_w * 0.65).max(3.0);

            // Full background ring track
            let track_steps = 40usize;
            let mut tb = PathBuilder::stroke(px(stroke_w));
            for i in 0..=track_steps {
                let a = -PI * 0.5 + (i as f32 / track_steps as f32) * 2.0 * PI;
                let p = point(px(cx + r * a.cos()), px(cy + r * a.sin()));
                if i == 0 {
                    tb.move_to(p);
                } else {
                    tb.line_to(p);
                }
            }
            if let Ok(path) = tb.build() {
                window.paint_path(path, track_color);
            }

            // Progress arc (or spinning 28% arc when compacting)
            let eff_share = if compacting {
                0.28
            } else if share > 0.0 {
                share.clamp(0.03, 1.0)
            } else {
                0.0
            };
            if eff_share > 0.0 {
                let start_angle = if compacting {
                    -PI * 0.5 + spin_phase_rad
                } else {
                    -PI * 0.5
                };
                let sweep = eff_share * 2.0 * PI;
                let steps = ((sweep / (2.0 * PI)) * 40.0).ceil().clamp(4.0, 40.0) as usize;
                let mut ib = PathBuilder::stroke(px(stroke_w));
                for i in 0..=steps {
                    let a = start_angle + (i as f32 / steps as f32) * sweep;
                    let p = point(px(cx + r * a.cos()), px(cy + r * a.sin()));
                    if i == 0 {
                        ib.move_to(p);
                    } else {
                        ib.line_to(p);
                    }
                }
                if let Ok(path) = ib.build() {
                    window.paint_path(path, indicator_color);
                }
            }
        },
    )
    .w(px(size_px))
    .h(px(size_px))
    .flex_shrink_0()
    .into_any_element()
}

/// Renders the `28x28` circular context meter trigger inside the composer toolbar right cluster.
pub fn render_composer_context_ring_button<V: 'static>(
    usage: &ContextUsageViewModel,
    popover_open: bool,
    now_ms: u64,
    palette: &TdesktopThemePalette,
    cx: &mut Context<V>,
    on_toggle: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> AnyElement {
    let ob = palette.openbot_palette();
    let hover_bg = ob.hover();
    let active_bg = ob.bg_control_active();
    let (track, indicator) = ring_colors(usage, palette);
    let spin_phase = if usage.compacting {
        ((now_ms % 900) as f32 / 900.0) * 2.0 * PI
    } else {
        0.0
    };

    div()
        .id("cmp-context-meter-btn")
        .w(px(28.0))
        .h(px(28.0))
        .rounded_full()
        .flex_shrink_0()
        .cursor_pointer()
        .when(popover_open, |el| el.bg(active_bg))
        .hover(move |s| s.bg(if popover_open { active_bg } else { hover_bg }))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_toggle(this, cx);
            }),
        )
        .child(paint_context_radial_ring(
            16.5,
            usage.used_share(),
            usage.compacting,
            spin_phase,
            track,
            indicator,
        ))
        .into_any_element()
}

/// Renders OpenBot's `ContextUsageBar` (single-fill by default matching screenshot, or multi-segment
/// colored breakdown when expanded) with the crisp vertical `autoCompactAt` threshold tick mark.
fn render_context_usage_bar(
    usage: &ContextUsageViewModel,
    breakdown_expanded: bool,
    palette: &TdesktopThemePalette,
) -> AnyElement {
    let ob = palette.openbot_palette();
    let is_dark = palette.mode.is_dark();
    let share = usage.used_share();
    let track_bg = if is_dark {
        rgb(0x2E2E32)
    } else {
        rgb(0xE2E2E7)
    };
    let fill_color = match usage.meter_level() {
        ContextMeterLevel::Warning => ob.warning(),
        ContextMeterLevel::Danger => ob.danger(),
        ContextMeterLevel::Quiet | ContextMeterLevel::Normal => {
            if is_dark {
                rgb(0xB4B4BA)
            } else {
                rgb(0x52525B)
            }
        }
    };
    let tick_color = ob.text_primary();
    let show_segments = breakdown_expanded && !usage.categories.is_empty();
    let cat_sum: u64 = usage.categories.iter().map(|(_, t)| *t).sum();

    // Fixed bar width (`254px` inside `286px` popover with `16px` horizontal padding)
    // ensures crisp pixel-accurate positioning of the threshold tick mark in GPUI.
    let bar_w = 254.0_f32;
    let bar_h = 6.0_f32;

    let mut track = div()
        .relative()
        .w(px(bar_w))
        .h(px(bar_h))
        .rounded(px(3.0))
        .bg(track_bg)
        .overflow_hidden()
        .flex()
        .items_center()
        .gap(px(if show_segments { 1.5 } else { 0.0 }));

    if show_segments && cat_sum > 0 {
        for (cat, toks) in &usage.categories {
            let seg_frac = (share as f64) * (*toks as f64) / (cat_sum as f64);
            let seg_w = ((seg_frac as f32) * bar_w).max(3.0);
            track = track.child(
                div()
                    .w(px(seg_w))
                    .h_full()
                    .rounded(px(2.0))
                    .bg(category_swatch_color(*cat, palette)),
            );
        }
    } else if share > 0.0 {
        let used_w = (share * bar_w).clamp(4.0, bar_w);
        track = track.child(
            div()
                .w(px(used_w))
                .h_full()
                .rounded(px(3.0))
                .bg(fill_color),
        );
    }

    let threshold_x = usage
        .auto_compact_at
        .map(|at| (at.clamp(0.05, 0.98) * bar_w - 1.0).clamp(0.0, bar_w - 2.0));

    div()
        .relative()
        .w(px(bar_w))
        .h(px(14.0))
        .flex()
        .items_center()
        .child(track)
        .when_some(threshold_x, |el, x_px| {
            el.child(
                div()
                    .id("context-usage-threshold-tick")
                    .absolute()
                    .left(px(x_px))
                    .top(px(0.0))
                    .w(px(2.0))
                    .h(px(14.0))
                    .rounded(px(1.0))
                    .bg(tick_color),
            )
        })
        .into_any_element()
}

/// Renders OpenBot's anchored `ContextUsage` popover card directly above the composer ring.
pub fn render_openbot_context_usage_popover<V: 'static>(
    usage: &ContextUsageViewModel,
    breakdown_expanded: bool,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, ContextPopoverUiAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let _ = (breakdown_expanded, cx, on_action);
    div().id("context-usage-popover").p(px(12.0)).rounded(px(12.0)).bg(rgb(palette.modal_bg)).border_1().border_color(rgb(palette.border_fg))
        .child(div().text_size(px(12.5)).text_color(rgb(palette.text_primary)).child(format!("{} · {}/{}", tr_str(lang_id, "上下文占用", "Context Usage"), usage.used_tokens, usage.window_tokens)))
        .into_any_element()
}

/// Renders OpenBot's `ComposerCompactionNotice` banner directly above the composer pill.
pub fn render_composer_compaction_notice<V: 'static>(
    usage: &ContextUsageViewModel,
    now_ms: u64,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_dismiss: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> Option<AnyElement> {
    let status = usage.compaction_status?;
    let started_at_ms = usage.compaction_started_at_ms.unwrap_or(now_ms);
    let elapsed_ms = now_ms.saturating_sub(started_at_ms);

    // Hold completed banner briefly (2s after completion), matching OpenBot COMPACTION_DONE_HOLD_MS.
    if status == ContextCompactionStatus::Completed {
        let finished_ms = usage
            .compaction_finished_at_ms
            .or(usage.compaction_started_at_ms)
            .unwrap_or(now_ms);
        if now_ms.saturating_sub(finished_ms) > COMPACTION_DONE_HOLD_MS {
            return None;
        }
    }

    let ob = palette.openbot_palette();
    let is_dark = palette.mode.is_dark();
    let is_zh = lang_id.starts_with("zh");
    let (accent, surface_bg, border_col) = match status {
        ContextCompactionStatus::Completed => (
            ob.success(),
            TdesktopThemePalette::rgba_with_alpha(
                if is_dark { 0x31CF76 } else { 0x1FA85A },
                if is_dark { 0.14 } else { 0.10 },
            ),
            TdesktopThemePalette::rgba_with_alpha(
                if is_dark { 0x31CF76 } else { 0x1FA85A },
                0.28,
            ),
        ),
        ContextCompactionStatus::Running | ContextCompactionStatus::Failed => (
            ob.warning(),
            TdesktopThemePalette::rgba_with_alpha(
                if is_dark { 0xFF9412 } else { 0xF08A00 },
                if is_dark { 0.14 } else { 0.10 },
            ),
            TdesktopThemePalette::rgba_with_alpha(
                if is_dark { 0xFF9412 } else { 0xF08A00 },
                0.28,
            ),
        ),
    };

    let icon_el: AnyElement = match status {
        ContextCompactionStatus::Running => {
            let phase = ((now_ms % 900) as f32 / 900.0) * 2.0 * PI;
            paint_context_radial_ring(
                14.0,
                0.28,
                true,
                phase,
                TdesktopThemePalette::rgba_with_alpha(0xFF9412, 0.22),
                accent,
            )
        }
        ContextCompactionStatus::Completed => {
            openbot_stage_icon(OpenBotStageIcon::CircleCheck, 14.5, accent)
        }
        ContextCompactionStatus::Failed => {
            openbot_stage_icon(OpenBotStageIcon::TriangleAlert, 14.5, accent)
        }
    };

    let title_str = compaction_status_label(status, usage.compaction_reason, is_zh);
    let hover_bg = ob.hover();

    let bar = div()
        .id("composer-compaction-notice")
        .w_full()
        .px(px(12.0))
        .py(px(7.0))
        .mb(px(6.0))
        .rounded(px(10.0))
        .bg(surface_bg)
        .border_1()
        .border_color(border_col)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .min_w(px(0.0))
                .flex_1()
                .child(icon_el)
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(accent)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(title_str),
                )
                .when(status == ContextCompactionStatus::Failed, |el| {
                    el.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(ob.text_secondary())
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(if is_zh {
                                "· 排队中的消息会继续执行。"
                            } else {
                                "· Queued messages continue."
                            }),
                    )
                }),
        )
        .child(if status == ContextCompactionStatus::Failed {
            div()
                .id("composer-compaction-notice-dismiss")
                .w(px(22.0))
                .h(px(22.0))
                .rounded_full()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        on_dismiss(this, cx);
                    }),
                )
                .child(openbot_stage_icon(OpenBotStageIcon::Close, 12.0, ob.text_secondary()))
                .into_any_element()
        } else {
            let progress_str = format_compaction_progress(
                status,
                elapsed_ms,
                usage.compaction_expected_ms,
            );
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(accent)
                .flex_shrink_0()
                .child(progress_str)
                .into_any_element()
        });

    Some(bar.into_any_element())
}

/// Renders OpenBot's inline `ContextCompactionMarker` inside the chat message timeline.
pub fn render_context_compaction_marker(
    msg_id: u64,
    marker: &ContextCompactionMarkerModel,
    timestamp: &str,
    now_ms: u64,
    palette: &TdesktopThemePalette,
    lang_id: &str,
) -> AnyElement {
    let ob = palette.openbot_palette();
    let is_zh = lang_id.starts_with("zh");

    let icon_el: AnyElement = match marker.status {
        ContextCompactionStatus::Running => {
            let phase = ((now_ms % 900) as f32 / 900.0) * 2.0 * PI;
            paint_context_radial_ring(
                13.0,
                0.28,
                true,
                phase,
                TdesktopThemePalette::rgba_with_alpha(0xFF9412, 0.22),
                ob.warning(),
            )
        }
        ContextCompactionStatus::Completed => {
            openbot_stage_icon(OpenBotStageIcon::CircleCheck, 13.5, ob.success())
        }
        ContextCompactionStatus::Failed => {
            openbot_stage_icon(OpenBotStageIcon::TriangleAlert, 13.5, ob.warning())
        }
    };

    let label = compaction_status_label(marker.status, marker.reason, is_zh);
    let delta_str = match (marker.before_tokens, marker.after_tokens) {
        (Some(before), Some(after)) => {
            let b = format_compact_tokens(before, is_zh);
            let a = format_compact_tokens(after, is_zh);
            Some(if is_zh {
                format!("· {b} → {a} 个 token")
            } else {
                format!("· {b} → {a} tokens")
            })
        }
        _ => None,
    };

    div()
        .id(SharedString::from(format!("ctx-compaction-marker-{msg_id}")))
        .w_full()
        .py(px(10.0))
        .px(px(16.0))
        .flex_shrink_0()
        .flex()
        .justify_center()
        .child(
            div()
                .max_w(px(680.0))
                .px(px(12.0))
                .py(px(5.0))
                .rounded_full()
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .child(icon_el)
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_secondary())
                        .child(label),
                )
                .when_some(delta_str, |el, delta| {
                    el.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(ob.text_muted())
                            .child(delta),
                    )
                })
                .when(marker.status == ContextCompactionStatus::Failed, |el| {
                    el.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(ob.text_muted())
                            .child(if is_zh {
                                "· 排队中的消息会继续执行。"
                            } else {
                                "· Queued messages continue."
                            }),
                    )
                })
                .when(!timestamp.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(ob.text_dim())
                            .child(timestamp.to_string()),
                    )
                }),
        )
        .into_any_element()
}
