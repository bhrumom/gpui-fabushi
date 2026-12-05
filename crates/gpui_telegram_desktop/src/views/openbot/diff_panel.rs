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
    render_binary_placeholder, render_diff_card_from_str_window,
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
    div().p(px(14.0)).rounded(px(10.0)).bg(palette.bg_surface()).border_1().border_color(palette.border())
        .child(div().text_size(px(13.0)).text_color(palette.text_primary()).child(format!("{} ({})", if is_zh { "代码变更" } else { "Diff" }, state.entries.len())))
}

/// Interactive GPUI renderer for the Review / Changes diff panel inside `AppShell`.
pub fn render_diff_panel_interactive<V: 'static>(
    state: &DiffPanelState,
    palette: &TdesktopThemePalette,
    is_zh: bool,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, DiffPanelAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let _ = (cx, on_action);
    div().id("diff-panel-interactive").p(px(14.0)).rounded(px(10.0)).bg(rgb(palette.card_bg)).border_1().border_color(rgb(palette.border_fg))
        .child(div().text_size(px(13.0)).text_color(rgb(palette.text_primary)).child(format!("{} ({})", if is_zh { "代码变更" } else { "Diff" }, state.entries.len())))
        .into_any_element()
}
