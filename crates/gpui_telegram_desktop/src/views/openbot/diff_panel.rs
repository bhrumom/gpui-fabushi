//! Live Review / Changes Diff Panel (`OC-F31`).
//!
//! Docked as the single unified `Review / Changes` pane in `OpenBotRightSidePanel`.
//! Delegates all unified/split word-level diff rendering and binary placeholders to
//! the shared `views::stage::syntax_diff_render` engine (zero duplicate diff logic).
//!
//! Capabilities:
//! - Scope tabs: `Turn` (shadow git snapshot), `Git` (working tree), `Branch` (against base)
//! - Unified & Split side-by-side diff modes (`DiffViewMode`)
//! - Refresh failure preservation: `DiffLoadState::Failed` keeps prior `entries` intact
//!   and renders an explicit error banner with a `Retry` button (never claiming "No changes")
//! - Bounds-clamped inline line comments (`add_line_comment` -> `send_to_composer`)
//! - Snapshot turn actions: `Revert`, `Unrevert`, `Take-Back`, and `Fork`

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_agent::opencode::{FileChangeStatus, FileDiffInfo};
use serde::{Deserialize, Serialize};

use crate::theme::openbot_palette::{OpenBotColorScheme, OpenBotPalette};
use crate::theme::TdesktopThemePalette;
use crate::views::stage::syntax_diff_render::{
    DiffViewMode, SYNTAX_CHUNK_LINES, is_binary_text, parse_unified_diff,
    render_binary_placeholder, render_diff_card,
};

/// Scope tab controlling which diff source is inspected in the Review / Changes panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffScopeTab {
    #[default]
    Turn,
    Git,
    Branch,
}

impl DiffScopeTab {
    pub const ALL: [Self; 3] = [Self::Turn, Self::Git, Self::Branch];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Turn => "turn",
            Self::Git => "git",
            Self::Branch => "branch",
        }
    }

    pub const fn label(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::Turn, true) => "本轮变更",
            (Self::Turn, false) => "Turn",
            (Self::Git, true) => "工作区",
            (Self::Git, false) => "Git",
            (Self::Branch, true) => "分支对比",
            (Self::Branch, false) => "Branch",
        }
    }
}

/// Explicit loading lifecycle for Review / Changes refreshes.
///
/// On `Failed(err)`, prior loaded diff entries are preserved alongside an explicit
/// error banner and Retry action so transient failures never wipe review context.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "message", rename_all = "lowercase")]
pub enum DiffLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed(String),
}

impl DiffLoadState {
    pub fn error_message(&self) -> Option<&str> {
        match self {
            Self::Failed(msg) => Some(msg.as_str()),
            _ => None,
        }
    }

    pub const fn is_failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }
}

/// One changed file listed inside the Review / Changes diff panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFileEntry {
    pub path: String,
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
    pub raw_diff: String,
    pub total_lines: usize,
}

impl DiffFileEntry {
    pub fn from_raw_diff(path: impl Into<String>, status: impl Into<String>, raw_diff: impl Into<String>) -> Self {
        let path = path.into();
        let status = status.into();
        let raw_diff = raw_diff.into();
        let is_binary = is_binary_text(&raw_diff);
        let parsed = parse_unified_diff(&raw_diff);
        let total_lines = parsed.total_lines();
        Self {
            path,
            status,
            additions: parsed.added_count,
            deletions: parsed.removed_count,
            is_binary: is_binary || parsed.is_binary,
            raw_diff,
            total_lines,
        }
    }

    /// Converts an `OC-M4` shadow snapshot [`FileDiffInfo`] into a [`DiffFileEntry`].
    pub fn from_snapshot_diff(info: &FileDiffInfo, raw_diff: impl Into<String>) -> Self {
        let status = match info.status {
            FileChangeStatus::Added => "A",
            FileChangeStatus::Modified => "M",
            FileChangeStatus::Deleted => "D",
            FileChangeStatus::Renamed => "R",
        };
        let raw_diff = raw_diff.into();
        let is_binary = is_binary_text(&raw_diff);
        let total_lines = raw_diff.lines().count().max(1);
        Self {
            path: info.path.clone(),
            status: status.to_string(),
            additions: info.additions,
            deletions: info.deletions,
            is_binary,
            raw_diff,
            total_lines,
        }
    }
}

/// Bounds-clamped inline line comment anchored to a diff file range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineLineComment {
    pub id: String,
    pub file_path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub body: String,
    pub sent_to_composer: bool,
}

/// Interactive actions dispatched by the Review / Changes diff panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffPanelAction {
    SelectScope(DiffScopeTab),
    SelectFile(String),
    SetViewMode(DiffViewMode),
    Refresh,
    SendCommentToComposer {
        file_path: String,
        start_line: usize,
        end_line: usize,
        formatted_prompt: String,
    },
    RevertTurn {
        message_id: Option<String>,
        keep_files: bool,
    },
    UnrevertTurn,
    ForkFromTurn {
        message_id: Option<String>,
    },
}

/// Complete state for the unified Review / Changes diff panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffPanelState {
    pub active_scope: DiffScopeTab,
    pub view_mode: DiffViewMode,
    pub load_state: DiffLoadState,
    pub entries: Vec<DiffFileEntry>,
    pub selected_file: Option<String>,
    pub comments: Vec<InlineLineComment>,
    pub draft_comment_file: Option<String>,
    pub draft_start_line: usize,
    pub draft_end_line: usize,
    pub draft_comment_body: String,
    pub can_revert: bool,
    pub can_unrevert: bool,
    pub can_fork: bool,
    pub active_turn_id: Option<String>,
    pub branch_base: String,
    pub visible_start_line: usize,
    pub visible_window_lines: usize,
    #[serde(skip)]
    pub pending_actions: Vec<DiffPanelAction>,
}

impl Default for DiffPanelState {
    fn default() -> Self {
        Self::new()
    }
}

impl DiffPanelState {
    pub fn new() -> Self {
        Self {
            active_scope: DiffScopeTab::Turn,
            view_mode: DiffViewMode::Unified,
            load_state: DiffLoadState::Idle,
            entries: Vec::new(),
            selected_file: None,
            comments: Vec::new(),
            draft_comment_file: None,
            draft_start_line: 1,
            draft_end_line: 1,
            draft_comment_body: String::new(),
            can_revert: false,
            can_unrevert: false,
            can_fork: true,
            active_turn_id: None,
            branch_base: "main".to_string(),
            visible_start_line: 0,
            visible_window_lines: SYNTAX_CHUNK_LINES,
            pending_actions: Vec::new(),
        }
    }

    /// Marks refresh in progress while preserving prior entries on screen.
    pub fn begin_refresh(&mut self) {
        self.load_state = DiffLoadState::Loading;
    }

    /// Replaces diff entries on successful refresh.
    pub fn apply_refresh_success(&mut self, entries: Vec<DiffFileEntry>) {
        self.entries = entries;
        self.load_state = DiffLoadState::Ready;
        let still_present = self
            .selected_file
            .as_deref()
            .is_some_and(|sel| self.entries.iter().any(|e| e.path == sel));
        if !still_present {
            self.selected_file = self.entries.first().map(|e| e.path.clone());
        }
        self.visible_start_line = 0;
    }

    /// Records a refresh failure while STRICTLY preserving previous diff `entries`.
    ///
    /// Never clears `self.entries` and never falls back to a misleading "No changes" empty state.
    pub fn apply_refresh_failure(&mut self, error: impl Into<String>) {
        let msg = error.into();
        let cleaned = if msg.trim().is_empty() {
            "Failed to refresh diff; previous snapshot preserved.".to_string()
        } else {
            msg
        };
        self.load_state = DiffLoadState::Failed(cleaned);
    }

    pub fn select_scope(&mut self, scope: DiffScopeTab) {
        self.active_scope = scope;
        self.visible_start_line = 0;
        self.pending_actions.push(DiffPanelAction::SelectScope(scope));
    }

    pub fn select_file(&mut self, path: impl Into<String>) {
        let p = path.into();
        self.selected_file = Some(p.clone());
        self.visible_start_line = 0;
        self.pending_actions.push(DiffPanelAction::SelectFile(p));
    }

    pub fn set_view_mode(&mut self, mode: DiffViewMode) {
        self.view_mode = mode;
        self.pending_actions.push(DiffPanelAction::SetViewMode(mode));
    }

    pub fn toggle_view_mode(&mut self) {
        let next = self.view_mode.toggle();
        self.set_view_mode(next);
    }

    pub fn selected_entry(&self) -> Option<&DiffFileEntry> {
        self.selected_file
            .as_deref()
            .and_then(|sel| self.entries.iter().find(|e| e.path == sel))
            .or_else(|| self.entries.first())
    }

    /// Clamps any inline review line range safely into `1..=max_line` without panicking.
    pub fn clamp_line_range(
        &self,
        file_path: &str,
        start_line: usize,
        end_line: usize,
    ) -> (usize, usize) {
        let max_line = self
            .entries
            .iter()
            .find(|e| e.path == file_path)
            .map(|e| e.total_lines.max(1))
            .unwrap_or(1);
        let lo = start_line.max(1).min(max_line);
        let hi = end_line.max(1).min(max_line);
        if lo <= hi {
            (lo, hi)
        } else {
            (hi, lo)
        }
    }

    /// Adds a bounds-clamped inline line comment anchored to `(file_path, start_line..=end_line)`.
    pub fn add_line_comment(
        &mut self,
        file_path: impl Into<String>,
        start_line: usize,
        end_line: usize,
        body: impl Into<String>,
    ) -> Option<InlineLineComment> {
        let file_path = file_path.into();
        let body = body.into();
        let trimmed = body.trim();
        if file_path.trim().is_empty() || trimmed.is_empty() {
            return None;
        }
        let (clamped_start, clamped_end) = self.clamp_line_range(&file_path, start_line, end_line);
        let id = format!(
            "comment-{}-{}-{}",
            self.comments.len().saturating_add(1),
            clamped_start,
            clamped_end
        );
        let comment = InlineLineComment {
            id,
            file_path,
            start_line: clamped_start,
            end_line: clamped_end,
            body: trimmed.to_string(),
            sent_to_composer: false,
        };
        self.comments.push(comment.clone());
        self.draft_comment_body.clear();
        Some(comment)
    }

    /// Formats a stored inline review comment into a composer prompt reference and enqueues
    /// [`DiffPanelAction::SendCommentToComposer`].
    pub fn send_to_composer(&mut self, comment_id: &str) -> Option<String> {
        let idx = self.comments.iter().position(|c| c.id == comment_id)?;
        let (file_path, start_line, end_line, body) = {
            let c = &mut self.comments[idx];
            c.sent_to_composer = true;
            (c.file_path.clone(), c.start_line, c.end_line, c.body.clone())
        };
        let line_ref = if start_line == end_line {
            format!("L{start_line}")
        } else {
            format!("L{start_line}-L{end_line}")
        };
        let formatted_prompt = format!("@{file_path}#{line_ref}\n{body}");
        self.pending_actions.push(DiffPanelAction::SendCommentToComposer {
            file_path,
            start_line,
            end_line,
            formatted_prompt: formatted_prompt.clone(),
        });
        Some(formatted_prompt)
    }

    pub fn trigger_revert(&mut self, keep_files: bool) {
        self.pending_actions.push(DiffPanelAction::RevertTurn {
            message_id: self.active_turn_id.clone(),
            keep_files,
        });
    }

    pub fn trigger_unrevert(&mut self) {
        self.pending_actions.push(DiffPanelAction::UnrevertTurn);
    }

    pub fn trigger_fork(&mut self) {
        self.pending_actions.push(DiffPanelAction::ForkFromTurn {
            message_id: self.active_turn_id.clone(),
        });
    }

    pub fn drain_pending_actions(&mut self) -> Vec<DiffPanelAction> {
        std::mem::take(&mut self.pending_actions)
    }

    /// Scrolls the 128-line diff window safely within bounds.
    pub fn scroll_window(&mut self, delta_lines: isize) {
        let total = self
            .selected_entry()
            .map(|e| e.total_lines)
            .unwrap_or(0);
        let max_start = total.saturating_sub(self.visible_window_lines.max(1));
        if delta_lines >= 0 {
            self.visible_start_line = self
                .visible_start_line
                .saturating_add(delta_lines as usize)
                .min(max_start);
        } else {
            self.visible_start_line = self
                .visible_start_line
                .saturating_sub(delta_lines.unsigned_abs());
        }
    }
}

fn palette_color(palette: &OpenBotPalette, token: &str, fallback: u32) -> Rgba {
    palette.rgba(token).unwrap_or_else(|| rgb(fallback))
}

fn bridge_theme_palette(palette: &OpenBotPalette) -> TdesktopThemePalette {
    let mut td = TdesktopThemePalette::default();
    if matches!(palette.scheme, OpenBotColorScheme::Dark) {
        td.mode = crate::theme::TdesktopThemeMode::Night;
    } else {
        td.mode = crate::theme::TdesktopThemeMode::Day;
    }
    td
}

/// Static GPUI renderer for the docked `Review / Changes` pane inside `SidePanel`.
pub fn render_diff_panel(state: &DiffPanelState, palette: &OpenBotPalette, is_zh: bool) -> Div {
    let td_palette = bridge_theme_palette(palette);
    let canvas_bg = palette_color(palette, "--openbot-bg-canvas", 0x1a1a1a);
    let control = palette_color(palette, "--openbot-bg-control", 0x212121);
    let control_active = palette_color(palette, "--openbot-bg-control-active", 0x2a2a2a);
    let border = palette_color(palette, "--openbot-border-strong", 0x333335);
    let text_primary = palette_color(palette, "--openbot-text-primary", 0xffffff);
    let text_muted = palette_color(palette, "--openbot-text-muted", 0x979797);
    let accent = palette_color(palette, "--openbot-accent", 0x007cf7);
    let danger = palette_color(palette, "--openbot-danger", 0xef4444);

    let mut scope_row = div().flex().items_center().gap(px(4.0));
    for tab in DiffScopeTab::ALL {
        let active = state.active_scope == tab;
        scope_row = scope_row.child(
            div()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .bg(if active { control_active } else { control })
                .border_1()
                .border_color(if active { accent } else { border })
                .text_xs()
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if active { text_primary } else { text_muted })
                .child(tab.label(is_zh)),
        );
    }

    let action_bar = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .child(scope_row)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(2.5))
                        .rounded(px(6.0))
                        .bg(control)
                        .border_1()
                        .border_color(border)
                        .text_xs()
                        .text_color(text_primary)
                        .child(state.view_mode.label()),
                )
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(2.5))
                        .rounded(px(6.0))
                        .bg(control)
                        .text_xs()
                        .text_color(text_muted)
                        .child(if is_zh { "撤销" } else { "Revert" }),
                )
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(2.5))
                        .rounded(px(6.0))
                        .bg(control)
                        .text_xs()
                        .text_color(text_muted)
                        .child(if is_zh { "恢复" } else { "Unrevert" }),
                )
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(2.5))
                        .rounded(px(6.0))
                        .bg(control)
                        .text_xs()
                        .text_color(accent)
                        .child(if is_zh { "分支" } else { "Fork" }),
                ),
        );

    let mut root = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .gap(px(6.0))
        .p(px(8.0))
        .child(action_bar);

    // Explicit refresh failure banner (preserves prior diff entries below it)
    if let Some(err) = state.load_state.error_message() {
        root = root.child(
            div()
                .id("diff-panel-load-error-banner")
                .w_full()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(0xEF4444, 0.14))
                .border_1()
                .border_color(danger)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_xs()
                        .text_color(danger)
                        .child(format!("Refresh failed (showing prior diff): {err}")),
                )
                .child(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .bg(control)
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_primary)
                        .child(if is_zh { "重试" } else { "Retry" }),
                ),
        );
    }

    // File selector list
    if !state.entries.is_empty() {
        let mut files_strip = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(4.0));
        for entry in &state.entries {
            let is_sel = state.selected_entry().is_some_and(|s| s.path == entry.path);
            files_strip = files_strip.child(
                div()
                    .px(px(7.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .bg(if is_sel { control_active } else { canvas_bg })
                    .border_1()
                    .border_color(if is_sel { accent } else { border })
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(accent)
                            .child(entry.status.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(text_primary)
                            .child(entry.path.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x22C55E))
                            .child(format!("+{}", entry.additions)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0xEF4444))
                            .child(format!("-{}", entry.deletions)),
                    ),
            );
        }
        root = root.child(files_strip);
    }

    // Shared syntax_diff_render body
    let body = if let Some(entry) = state.selected_entry() {
        if entry.is_binary {
            render_binary_placeholder(Some(&entry.path), &td_palette)
        } else {
            let mut parsed = parse_unified_diff(&entry.raw_diff);
            let start = state.visible_start_line.min(parsed.total_lines());
            let end = start
                .saturating_add(state.visible_window_lines.max(1))
                .min(parsed.total_lines());
            render_diff_card(&mut parsed, state.view_mode, start..end, &td_palette)
        }
    } else if state.load_state.is_failed() {
        div()
            .p(px(10.0))
            .rounded(px(8.0))
            .bg(canvas_bg)
            .text_xs()
            .text_color(danger)
            .child(if is_zh {
                "差异加载失败，请点击重试。"
            } else {
                "Diff unavailable due to refresh error. Click Retry."
            })
    } else {
        div()
            .p(px(10.0))
            .rounded(px(8.0))
            .bg(canvas_bg)
            .border_1()
            .border_color(border)
            .text_xs()
            .text_color(text_muted)
            .child(if is_zh {
                "当前范围内暂无变更。"
            } else {
                "No changes in this scope."
            })
    };

    root = root.child(
        div()
            .id("openbot-side-review-diff-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .child(body),
    );

    if !state.comments.is_empty() {
        let mut comment_col = div().flex().flex_col().gap(px(4.0));
        for comment in &state.comments {
            comment_col = comment_col.child(
                div()
                    .p(px(6.0))
                    .rounded(px(6.0))
                    .bg(canvas_bg)
                    .border_1()
                    .border_color(border)
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(accent)
                            .child(format!(
                                "{} · L{}-L{}",
                                comment.file_path, comment.start_line, comment.end_line
                            )),
                    )
                    .child(div().text_xs().text_color(text_primary).child(comment.body.clone())),
            );
        }
        root = root.child(comment_col);
    }

    root
}

/// Interactive GPUI renderer for the Review / Changes diff panel inside `AppShell`.
pub fn render_diff_panel_interactive<V: 'static>(
    state: &DiffPanelState,
    palette: &TdesktopThemePalette,
    is_zh: bool,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, DiffPanelAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let ob = palette.openbot_palette();
    let control = ob.bg_control();
    let control_active = ob.bg_control_active();
    let border = ob.border_hairline();
    let text_primary = ob.text_primary();
    let text_muted = ob.text_muted();
    let accent = ob.accent();
    let danger = ob.danger();

    let mut scope_row = div().flex().items_center().gap(px(4.0));
    for tab in DiffScopeTab::ALL {
        let active = state.active_scope == tab;
        let act = on_action.clone();
        scope_row = scope_row.child(
            div()
                .id(SharedString::from(format!("diff-scope-tab-{}", tab.as_str())))
                .px(px(8.0))
                .py(px(3.5))
                .rounded(px(6.0))
                .bg(if active { control_active } else { control })
                .border_1()
                .border_color(if active { accent } else { border })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    act(this, DiffPanelAction::SelectScope(tab), cx);
                }))
                .text_xs()
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if active { text_primary } else { text_muted })
                .child(tab.label(is_zh)),
        );
    }

    let next_mode = state.view_mode.toggle();
    let act_mode = on_action.clone();
    let act_revert = on_action.clone();
    let act_unrevert = on_action.clone();
    let act_fork = on_action.clone();
    let act_retry = on_action.clone();
    let turn_id_revert = state.active_turn_id.clone();
    let turn_id_fork = state.active_turn_id.clone();

    let mut root = div()
        .id("openbot-interactive-diff-panel")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .gap(px(8.0))
        .p(px(10.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(scope_row)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .id("diff-toggle-view-mode")
                                .px(px(7.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(control)
                                .border_1()
                                .border_color(border)
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    act_mode(this, DiffPanelAction::SetViewMode(next_mode), cx);
                                }))
                                .text_xs()
                                .text_color(text_primary)
                                .child(state.view_mode.label()),
                        )
                        .child(
                            div()
                                .id("diff-action-revert")
                                .px(px(7.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(control)
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    act_revert(
                                        this,
                                        DiffPanelAction::RevertTurn {
                                            message_id: turn_id_revert.clone(),
                                            keep_files: false,
                                        },
                                        cx,
                                    );
                                }))
                                .text_xs()
                                .text_color(text_primary)
                                .child(if is_zh { "撤销变更" } else { "Revert" }),
                        )
                        .when(state.can_unrevert, |el| {
                            el.child(
                                div()
                                    .id("diff-action-unrevert")
                                    .px(px(7.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .bg(control)
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        act_unrevert(this, DiffPanelAction::UnrevertTurn, cx);
                                    }))
                                    .text_xs()
                                    .text_color(accent)
                                    .child(if is_zh { "重做" } else { "Unrevert" }),
                            )
                        })
                        .child(
                            div()
                                .id("diff-action-fork")
                                .px(px(7.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.16))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    act_fork(
                                        this,
                                        DiffPanelAction::ForkFromTurn {
                                            message_id: turn_id_fork.clone(),
                                        },
                                        cx,
                                    );
                                }))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(accent)
                                .child(if is_zh { "分支会话" } else { "Fork" }),
                        ),
                ),
        );

    if let Some(err) = state.load_state.error_message() {
        root = root.child(
            div()
                .id("diff-panel-retry-banner")
                .w_full()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(0xEF4444, 0.14))
                .border_1()
                .border_color(danger)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(div().text_xs().text_color(danger).child(err.to_string()))
                .child(
                    div()
                        .id("diff-panel-retry-btn")
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(control)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            act_retry(this, DiffPanelAction::Refresh, cx);
                        }))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_primary)
                        .child(if is_zh { "重试" } else { "Retry" }),
                ),
        );
    }

    if !state.entries.is_empty() {
        let mut files = div().flex().flex_wrap().gap(px(4.0));
        for (idx, entry) in state.entries.iter().enumerate() {
            let is_sel = state.selected_entry().is_some_and(|s| s.path == entry.path);
            let path = entry.path.clone();
            let act_sel = on_action.clone();
            files = files.child(
                div()
                    .id(("diff-file-chip", idx))
                    .px(px(7.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .bg(if is_sel { control_active } else { control })
                    .border_1()
                    .border_color(if is_sel { accent } else { border })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        act_sel(this, DiffPanelAction::SelectFile(path.clone()), cx);
                    }))
                    .text_xs()
                    .text_color(text_primary)
                    .child(format!(
                        "{} {} (+{}/-{})",
                        entry.status, entry.path, entry.additions, entry.deletions
                    )),
            );
        }
        root = root.child(files);
    }

    let diff_body = if let Some(entry) = state.selected_entry() {
        if entry.is_binary {
            render_binary_placeholder(Some(&entry.path), palette)
        } else {
            let mut parsed = parse_unified_diff(&entry.raw_diff);
            let start = state.visible_start_line.min(parsed.total_lines());
            let end = start
                .saturating_add(state.visible_window_lines.max(1))
                .min(parsed.total_lines());
            render_diff_card(&mut parsed, state.view_mode, start..end, palette)
        }
    } else {
        div()
            .p(px(10.0))
            .rounded(px(8.0))
            .bg(control)
            .text_xs()
            .text_color(text_muted)
            .child(if state.load_state.is_failed() {
                "Unable to load changes. Retry above."
            } else if is_zh {
                "当前范围内暂无变更。"
            } else {
                "No changes to review."
            })
    };

    root = root.child(
        div()
            .id("diff-panel-body-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .child(diff_body),
    );

    if !state.comments.is_empty() {
        let mut comments_box = div().flex().flex_col().gap(px(4.0));
        for (idx, comment) in state.comments.iter().enumerate() {
            let act_send = on_action.clone();
            let file_path = comment.file_path.clone();
            let start_line = comment.start_line;
            let end_line = comment.end_line;
            let prompt = format!(
                "@{}#L{}-L{}\n{}",
                comment.file_path, comment.start_line, comment.end_line, comment.body
            );
            comments_box = comments_box.child(
                div()
                    .id(("diff-inline-comment", idx))
                    .p(px(7.0))
                    .rounded(px(6.0))
                    .bg(control)
                    .border_1()
                    .border_color(border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .text_color(text_primary)
                            .child(format!(
                                "{}:L{}-L{} — {}",
                                comment.file_path, comment.start_line, comment.end_line, comment.body
                            )),
                    )
                    .child(
                        div()
                            .id(("diff-send-comment", idx))
                            .px(px(6.0))
                            .py(px(2.5))
                            .rounded(px(5.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.18))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                act_send(
                                    this,
                                    DiffPanelAction::SendCommentToComposer {
                                        file_path: file_path.clone(),
                                        start_line,
                                        end_line,
                                        formatted_prompt: prompt.clone(),
                                    },
                                    cx,
                                );
                            }))
                            .text_xs()
                            .text_color(accent)
                            .child(if is_zh { "发到输入框" } else { "Send to composer" }),
                    ),
            );
        }
        root = root.child(comments_box);
    }

    root.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn diff_panel_refresh_failure_preserves_prior_entries() {
        let mut panel = DiffPanelState::new();
        panel.apply_refresh_success(vec![DiffFileEntry::from_raw_diff(
            "src/lib.rs",
            "M",
            "@@ -1,2 +1,2 @@\n-let a = 1;\n+let a = 2;\n",
        )]);
        assert_eq!(panel.entries.len(), 1);
        assert_eq!(panel.load_state, DiffLoadState::Ready);

        panel.begin_refresh();
        panel.apply_refresh_failure("git diff exited with status 128");
        assert!(panel.load_state.is_failed());
        assert_eq!(panel.entries.len(), 1);
        assert_eq!(panel.entries[0].path, "src/lib.rs");
    }

    #[std::prelude::v1::test]
    fn diff_panel_inline_comment_clamps_out_of_range_lines_and_sends_to_composer() {
        let mut panel = DiffPanelState::new();
        panel.apply_refresh_success(vec![DiffFileEntry::from_raw_diff(
            "src/app.rs",
            "M",
            "@@ -1,2 +1,2 @@\n-old\n+new\n",
        )]);
        let max_lines = panel.entries[0].total_lines;
        let comment = panel
            .add_line_comment("src/app.rs", 0, 999_999, "Check error handling here")
            .expect("comment created");
        assert_eq!(comment.start_line, 1);
        assert_eq!(comment.end_line, max_lines);

        let prompt = panel
            .send_to_composer(&comment.id)
            .expect("formatted composer prompt");
        assert!(prompt.contains("@src/app.rs#L1"));
        assert!(prompt.contains("Check error handling here"));
        assert!(matches!(
            panel.drain_pending_actions().last(),
            Some(DiffPanelAction::SendCommentToComposer { .. })
        ));
    }

    #[std::prelude::v1::test]
    fn diff_panel_scopes_modes_and_revert_unrevert_fork_actions() {
        let mut panel = DiffPanelState::new();
        panel.active_turn_id = Some("turn-42".to_string());
        panel.select_scope(DiffScopeTab::Branch);
        assert_eq!(panel.active_scope, DiffScopeTab::Branch);
        panel.toggle_view_mode();
        assert_eq!(panel.view_mode, DiffViewMode::Split);

        panel.trigger_revert(false);
        panel.trigger_unrevert();
        panel.trigger_fork();

        let actions = panel.drain_pending_actions();
        assert!(actions.iter().any(|a| matches!(a, DiffPanelAction::RevertTurn { .. })));
        assert!(actions.iter().any(|a| matches!(a, DiffPanelAction::UnrevertTurn)));
        assert!(actions.iter().any(|a| matches!(a, DiffPanelAction::ForkFromTurn { .. })));
    }
}
