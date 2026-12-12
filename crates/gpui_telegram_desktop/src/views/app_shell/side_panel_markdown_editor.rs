//! Muse-Style Right-Sidebar Markdown Document Tab Editor (`SOUL.md`, `MEMORY.md`, and `Page` tabs).
//!
//! Provides:
//! - Per-bot isolated `SOUL.md` (Persona) & `MEMORY.md` (Long-Term Memory) tab binding,
//!   atomic persistence, live snapshot reload, and two-way Agent <-> Editor synchronization.
//! - Full multi-line UTF-8 cursor & selection engine (mouse click, drag selection, double-click word,
//!   triple-click line, Shift+Click, Up/Down/Left/Right/Home/End/Alt+Arrow/Cmd+Arrow, 100-step Undo/Redo,
//!   Cmd+A/C/X/V/B/I/S, smart Markdown list auto-continuation on Enter, and inline CJK IME preedit).
//! - Top formatting toolbar (`B`, `I`, `H1`, `H2`, `H3`, Bullet List, Ordered List, Tidy, Preview/More)
//!   and non-file `"About this file."` / `"关于此文件。"` header note matching Muse.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

use fabushi_harness::BotMarkdownDocKind;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::net::hermes_client::HermesSoulDto;
use gpui_telegram_proto::UpdateBotComputerRequest;
use gpui_telegram_proto::miniapp_contracts::FabushiBotSummaryDto;
use serde::{Deserialize, Serialize};

use crate::components::ui::{
    ImeAnchorKey, evaluate_and_schedule_caret_blink, notify_caret_activity, record_ime_caret_anchor,
};
use crate::i18n::tr_str;
use crate::theme::TdesktopThemePalette;
use crate::views::app_shell::shell_bot_fusion::{WorkspaceCustomTab, WorkspaceCustomTabKind};
use crate::views::composer::composer_ui::PaintedComposerTextLayout;
use crate::views::composer::editor_state::{
    clamp_char_boundary, line_range_at, next_char_boundary, prev_char_boundary,
};
use crate::views::shell::AppShell;
use crate::views::stage::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};
use crate::views::stage::selectable_text::word_range_at;

/// Metadata binding a right-sidebar custom tab to a specific bot's `SOUL.md` or `MEMORY.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotBoundMarkdownDoc {
    pub bot_user_id: i64,
    pub bot_name: String,
    pub bot_handle: String,
    pub doc_kind: BotMarkdownDocKind,
    pub file_path: Option<String>,
    pub dirty: bool,
    pub last_saved_at_ms: i64,
    pub last_synced_disk_content: String,
    pub preview_mode: bool,
    pub more_menu_open: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SideDocDragMode {
    None,
    Char,
    Word(Range<usize>),
    Line(Range<usize>),
}

/// Interactive multi-line cursor, selection, undo/redo, and GPUI layout handle state
/// attached to every `WorkspaceCustomTab`.
#[derive(Clone)]
pub struct SidePanelDocEditorRuntime {
    pub cursor_index: usize,
    pub selection_anchor: Option<usize>,
    pub undo_stack: Vec<(String, usize)>,
    pub redo_stack: Vec<(String, usize)>,
    pub scroll_handle: ScrollHandle,
    pub painted_layout: Rc<RefCell<Option<PaintedComposerTextLayout>>>,
    pub dragging_selection: Rc<Cell<bool>>,
    pub drag_mode: SideDocDragMode,
    pub scroll_caret_into_view: bool,
}

impl std::fmt::Debug for SidePanelDocEditorRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SidePanelDocEditorRuntime")
            .field("cursor_index", &self.cursor_index)
            .field("selection_anchor", &self.selection_anchor)
            .field("undo_depth", &self.undo_stack.len())
            .finish()
    }
}

impl Default for SidePanelDocEditorRuntime {
    fn default() -> Self {
        Self::new(0)
    }
}

impl SidePanelDocEditorRuntime {
    pub fn new(initial_cursor: usize) -> Self {
        Self {
            cursor_index: initial_cursor,
            selection_anchor: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            scroll_handle: ScrollHandle::new(),
            painted_layout: Rc::new(RefCell::new(None)),
            dragging_selection: Rc::new(Cell::new(false)),
            drag_mode: SideDocDragMode::None,
            scroll_caret_into_view: false,
        }
    }

    pub fn clamp_to_body(&mut self, body: &str) {
        self.cursor_index = clamp_char_boundary(body, self.cursor_index);
        if let Some(anc) = self.selection_anchor {
            let clamped_anc = clamp_char_boundary(body, anc);
            if clamped_anc == self.cursor_index {
                self.selection_anchor = None;
            } else {
                self.selection_anchor = Some(clamped_anc);
            }
        }
    }

    pub fn push_undo(&mut self, body: &str) {
        let cur = clamp_char_boundary(body, self.cursor_index);
        let snap = (body.to_string(), cur);
        if self.undo_stack.last() != Some(&snap) {
            self.undo_stack.push(snap);
            if self.undo_stack.len() > 100 {
                self.undo_stack.remove(0);
            }
            self.redo_stack.clear();
        }
    }

    pub fn undo(&mut self, body: &mut String) -> bool {
        if let Some((prev_buf, prev_cur)) = self.undo_stack.pop() {
            let cur = clamp_char_boundary(body, self.cursor_index);
            self.redo_stack.push((body.clone(), cur));
            *body = prev_buf;
            self.cursor_index = clamp_char_boundary(body, prev_cur);
            self.selection_anchor = None;
            self.scroll_caret_into_view = true;
            return true;
        }
        false
    }

    pub fn redo(&mut self, body: &mut String) -> bool {
        if let Some((next_buf, next_cur)) = self.redo_stack.pop() {
            let cur = clamp_char_boundary(body, self.cursor_index);
            self.undo_stack.push((body.clone(), cur));
            *body = next_buf;
            self.cursor_index = clamp_char_boundary(body, next_cur);
            self.selection_anchor = None;
            self.scroll_caret_into_view = true;
            return true;
        }
        false
    }

    pub fn selected_range(&self, body: &str) -> Option<(usize, usize)> {
        let cur = clamp_char_boundary(body, self.cursor_index);
        self.selection_anchor.and_then(|raw_anc| {
            let anc = clamp_char_boundary(body, raw_anc);
            if anc == cur {
                None
            } else {
                Some((anc.min(cur), anc.max(cur)))
            }
        })
    }

    pub fn selected_text<'a>(&self, body: &'a str) -> Option<&'a str> {
        self.selected_range(body).and_then(|(s, e)| body.get(s..e))
    }

    pub fn select_all(&mut self, body: &str) {
        self.finish_mouse_selection();
        if body.is_empty() {
            self.selection_anchor = None;
            self.cursor_index = 0;
        } else {
            self.selection_anchor = Some(0);
            self.cursor_index = body.len();
        }
    }

    pub fn begin_mouse_selection(
        &mut self,
        body: &str,
        byte_idx: usize,
        click_count: usize,
        shift: bool,
    ) {
        let target = clamp_char_boundary(body, byte_idx);
        if shift {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(clamp_char_boundary(body, self.cursor_index));
            }
            self.cursor_index = target;
            self.dragging_selection.set(true);
            self.drag_mode = SideDocDragMode::Char;
            return;
        }
        match click_count {
            2 => {
                let r = word_range_at(body, target);
                self.selection_anchor = (r.start != r.end).then_some(r.start);
                self.cursor_index = r.end;
                self.dragging_selection.set(true);
                self.drag_mode = SideDocDragMode::Word(r);
            }
            n if n >= 3 => {
                let r = line_range_at(body, target);
                self.selection_anchor = (r.start != r.end).then_some(r.start);
                self.cursor_index = r.end;
                self.dragging_selection.set(true);
                self.drag_mode = SideDocDragMode::Line(r);
            }
            _ => {
                self.selection_anchor = Some(target);
                self.cursor_index = target;
                self.dragging_selection.set(true);
                self.drag_mode = SideDocDragMode::Char;
            }
        }
    }

    pub fn update_mouse_selection(&mut self, body: &str, byte_idx: usize) -> bool {
        if !self.dragging_selection.get() {
            return false;
        }
        let target = clamp_char_boundary(body, byte_idx);
        let prev = (self.selection_anchor, self.cursor_index);
        match &self.drag_mode {
            SideDocDragMode::None => return false,
            SideDocDragMode::Char => {
                if self.selection_anchor.is_none() {
                    self.selection_anchor = Some(target);
                }
                self.cursor_index = target;
            }
            SideDocDragMode::Word(origin) => {
                let cur_word = word_range_at(body, target);
                if cur_word.start < origin.start {
                    self.selection_anchor = Some(origin.end);
                    self.cursor_index = cur_word.start;
                } else {
                    self.selection_anchor = Some(origin.start);
                    self.cursor_index = cur_word.end;
                }
            }
            SideDocDragMode::Line(origin) => {
                let cur_line = line_range_at(body, target);
                if cur_line.start < origin.start {
                    self.selection_anchor = Some(origin.end);
                    self.cursor_index = cur_line.start;
                } else {
                    self.selection_anchor = Some(origin.start);
                    self.cursor_index = cur_line.end;
                }
            }
        }
        prev != (self.selection_anchor, self.cursor_index)
    }

    pub fn finish_mouse_selection(&mut self) {
        self.dragging_selection.set(false);
        self.drag_mode = SideDocDragMode::None;
        if self.selection_anchor == Some(self.cursor_index) {
            self.selection_anchor = None;
        }
    }

    pub fn insert_text(&mut self, body: &mut String, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        self.finish_mouse_selection();
        self.push_undo(body);
        let cur = clamp_char_boundary(body, self.cursor_index);
        if let Some((s, e)) = self.selected_range(body) {
            body.replace_range(s..e, text);
            self.cursor_index = s + text.len();
            self.selection_anchor = None;
        } else {
            body.insert_str(cur, text);
            self.cursor_index = cur + text.len();
        }
        self.scroll_caret_into_view = true;
        true
    }

    /// Inserts a newline with smart Markdown list continuation (`- `, `* `, `• `, `1. `).
    pub fn insert_smart_newline(&mut self, body: &mut String) -> bool {
        self.finish_mouse_selection();
        self.push_undo(body);
        let cur = clamp_char_boundary(body, self.cursor_index);
        if let Some((s, e)) = self.selected_range(body) {
            body.replace_range(s..e, "\n");
            self.cursor_index = s + 1;
            self.selection_anchor = None;
            self.scroll_caret_into_view = true;
            return true;
        }

        let line_start = body[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_end = body[cur..]
            .find('\n')
            .map(|off| cur + off)
            .unwrap_or(body.len());
        let line_before_cursor = &body[line_start..cur];
        let full_line = &body[line_start..line_end];
        let indent_len = line_before_cursor
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();
        let indent = body[line_start..line_start + indent_len].to_string();
        let rest_line = &full_line[indent_len.min(full_line.len())..];

        for marker in ["- ", "* ", "• "] {
            if let Some(after_marker) = rest_line.strip_prefix(marker) {
                if after_marker.trim().is_empty() && cur == line_end {
                    // Pressing Enter on an empty bullet exits the list cleanly.
                    body.replace_range(line_start..line_end, "");
                    self.cursor_index = line_start;
                    self.scroll_caret_into_view = true;
                    return true;
                }
                if cur > line_start + indent_len {
                    let ins = format!("\n{indent}{marker}");
                    body.insert_str(cur, &ins);
                    self.cursor_index = cur + ins.len();
                    self.scroll_caret_into_view = true;
                    return true;
                }
            }
        }

        let digits_len = rest_line.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0 && rest_line[digits_len..].starts_with(". ") {
            let after_num = &rest_line[digits_len + 2..];
            if after_num.trim().is_empty() && cur == line_end {
                body.replace_range(line_start..line_end, "");
                self.cursor_index = line_start;
                self.scroll_caret_into_view = true;
                return true;
            }
            if let Ok(num) = rest_line[..digits_len].parse::<u32>() {
                if cur > line_start + indent_len {
                    let ins = format!("\n{indent}{}. ", num.saturating_add(1));
                    body.insert_str(cur, &ins);
                    self.cursor_index = cur + ins.len();
                    self.scroll_caret_into_view = true;
                    return true;
                }
            }
        }

        body.insert(cur, '\n');
        self.cursor_index = cur + 1;
        self.scroll_caret_into_view = true;
        true
    }

    pub fn replace_utf8_range(
        &mut self,
        body: &mut String,
        start: usize,
        end: usize,
        text: &str,
    ) -> bool {
        self.finish_mouse_selection();
        let s = clamp_char_boundary(body, start);
        let e = clamp_char_boundary(body, end).max(s);
        if s == e && text.is_empty() {
            return false;
        }
        self.push_undo(body);
        body.replace_range(s..e, text);
        self.cursor_index = s + text.len();
        self.selection_anchor = None;
        self.scroll_caret_into_view = true;
        true
    }

    pub fn backspace(&mut self, body: &mut String, by_word: bool) -> bool {
        self.finish_mouse_selection();
        let cur = clamp_char_boundary(body, self.cursor_index);
        if let Some((s, e)) = self.selected_range(body) {
            self.push_undo(body);
            body.replace_range(s..e, "");
            self.cursor_index = s;
            self.selection_anchor = None;
            self.scroll_caret_into_view = true;
            return true;
        }
        if cur == 0 {
            return false;
        }
        self.push_undo(body);
        let prev = if by_word {
            prev_word_pos(body, cur)
        } else {
            prev_char_boundary(body, cur)
        };
        body.replace_range(prev..cur, "");
        self.cursor_index = prev;
        self.scroll_caret_into_view = true;
        true
    }

    pub fn delete_forward(&mut self, body: &mut String) -> bool {
        self.finish_mouse_selection();
        let cur = clamp_char_boundary(body, self.cursor_index);
        if let Some((s, e)) = self.selected_range(body) {
            self.push_undo(body);
            body.replace_range(s..e, "");
            self.cursor_index = s;
            self.selection_anchor = None;
            self.scroll_caret_into_view = true;
            return true;
        }
        if cur >= body.len() {
            return false;
        }
        self.push_undo(body);
        let next = next_char_boundary(body, cur);
        body.replace_range(cur..next, "");
        self.scroll_caret_into_view = true;
        true
    }

    pub fn delete_to_line_start(&mut self, body: &mut String) -> bool {
        self.finish_mouse_selection();
        let cur = clamp_char_boundary(body, self.cursor_index);
        if self.selected_range(body).is_some() {
            return self.backspace(body, false);
        }
        if cur == 0 {
            return false;
        }
        let line_start = body[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let delete_from = if line_start == cur {
            prev_char_boundary(body, cur)
        } else {
            line_start
        };
        if delete_from < cur {
            self.push_undo(body);
            body.replace_range(delete_from..cur, "");
            self.cursor_index = delete_from;
            self.selection_anchor = None;
            self.scroll_caret_into_view = true;
            return true;
        }
        false
    }

    pub fn move_cursor(&mut self, body: &str, key: &str, shift: bool, alt: bool, cmd: bool) -> bool {
        self.finish_mouse_selection();
        let cur = clamp_char_boundary(body, self.cursor_index);
        let prepare_sel = |sel_anchor: &mut Option<usize>| {
            if shift && sel_anchor.is_none() {
                *sel_anchor = Some(cur);
            } else if !shift {
                *sel_anchor = None;
            }
        };

        match key {
            "left" => {
                if !shift {
                    if let Some((s, _)) = self.selected_range(body) {
                        self.cursor_index = if cmd {
                            body[..s].rfind('\n').map(|i| i + 1).unwrap_or(0)
                        } else {
                            s
                        };
                        self.selection_anchor = None;
                        self.scroll_caret_into_view = true;
                        return true;
                    }
                }
                prepare_sel(&mut self.selection_anchor);
                self.cursor_index = if cmd {
                    body[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0)
                } else if alt {
                    prev_word_pos(body, cur)
                } else {
                    prev_char_boundary(body, cur)
                };
            }
            "right" => {
                if !shift {
                    if let Some((_, e)) = self.selected_range(body) {
                        self.cursor_index = if cmd {
                            body[e..].find('\n').map(|off| e + off).unwrap_or(body.len())
                        } else {
                            e
                        };
                        self.selection_anchor = None;
                        self.scroll_caret_into_view = true;
                        return true;
                    }
                }
                prepare_sel(&mut self.selection_anchor);
                self.cursor_index = if cmd {
                    body[cur..]
                        .find('\n')
                        .map(|off| cur + off)
                        .unwrap_or(body.len())
                } else if alt {
                    next_word_pos(body, cur)
                } else {
                    next_char_boundary(body, cur)
                };
            }
            "home" => {
                prepare_sel(&mut self.selection_anchor);
                self.cursor_index = if cmd {
                    0
                } else {
                    body[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0)
                };
            }
            "end" => {
                prepare_sel(&mut self.selection_anchor);
                self.cursor_index = if cmd {
                    body.len()
                } else {
                    body[cur..]
                        .find('\n')
                        .map(|off| cur + off)
                        .unwrap_or(body.len())
                };
            }
            "up" => {
                prepare_sel(&mut self.selection_anchor);
                if cmd {
                    self.cursor_index = 0;
                } else {
                    let line_start = body[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0);
                    if line_start == 0 {
                        self.cursor_index = 0;
                    } else {
                        let col_chars = body[line_start..cur].chars().count();
                        let prev_line_end = line_start - 1;
                        let prev_line_start =
                            body[..prev_line_end].rfind('\n').map(|i| i + 1).unwrap_or(0);
                        let prev_line = &body[prev_line_start..prev_line_end];
                        let byte_off = prev_line
                            .char_indices()
                            .nth(col_chars)
                            .map(|(i, _)| i)
                            .unwrap_or(prev_line.len());
                        self.cursor_index = prev_line_start + byte_off;
                    }
                }
            }
            "down" => {
                prepare_sel(&mut self.selection_anchor);
                if cmd {
                    self.cursor_index = body.len();
                } else {
                    let line_start = body[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0);
                    let col_chars = body[line_start..cur].chars().count();
                    if let Some(rel_nl) = body[cur..].find('\n') {
                        let next_line_start = cur + rel_nl + 1;
                        let next_line_end = body[next_line_start..]
                            .find('\n')
                            .map(|off| next_line_start + off)
                            .unwrap_or(body.len());
                        let next_line = &body[next_line_start..next_line_end];
                        let byte_off = next_line
                            .char_indices()
                            .nth(col_chars)
                            .map(|(i, _)| i)
                            .unwrap_or(next_line.len());
                        self.cursor_index = next_line_start + byte_off;
                    } else {
                        self.cursor_index = body.len();
                    }
                }
            }
            _ => return false,
        }
        if self.selection_anchor == Some(self.cursor_index) {
            self.selection_anchor = None;
        }
        self.scroll_caret_into_view = true;
        true
    }

    /// Toggles `**bold**` around the active selection (or inserts `****` and positions cursor inside).
    pub fn toggle_bold(&mut self, body: &mut String) {
        self.toggle_inline_wrap(body, "**");
    }

    /// Toggles `*italic*` around the active selection (or inserts `**` and positions cursor inside).
    pub fn toggle_italic(&mut self, body: &mut String) {
        self.toggle_inline_wrap(body, "*");
    }

    fn toggle_inline_wrap(&mut self, body: &mut String, marker: &str) {
        self.finish_mouse_selection();
        self.push_undo(body);
        let cur = clamp_char_boundary(body, self.cursor_index);
        let mlen = marker.len();
        if let Some((s, e)) = self.selected_range(body) {
            let selected = &body[s..e];
            if selected.len() >= mlen * 2
                && selected.starts_with(marker)
                && selected.ends_with(marker)
                && !(marker == "*" && selected.starts_with("**") && selected.ends_with("**"))
            {
                let unwrapped = selected[mlen..selected.len() - mlen].to_string();
                body.replace_range(s..e, &unwrapped);
                self.selection_anchor = Some(s);
                self.cursor_index = s + unwrapped.len();
            } else if body[..s].ends_with(marker)
                && body[e..].starts_with(marker)
                && !(marker == "*" && body[..s].ends_with("**") && body[e..].starts_with("**"))
            {
                let inner = body[s..e].to_string();
                body.replace_range(s - mlen..e + mlen, &inner);
                self.selection_anchor = Some(s - mlen);
                self.cursor_index = s - mlen + inner.len();
            } else {
                let inner = selected.to_string();
                let wrapped = format!("{marker}{inner}{marker}");
                body.replace_range(s..e, &wrapped);
                self.selection_anchor = Some(s + mlen);
                self.cursor_index = s + mlen + inner.len();
            }
        } else {
            let pair = format!("{marker}{marker}");
            body.insert_str(cur, &pair);
            self.cursor_index = cur + mlen;
        }
        self.scroll_caret_into_view = true;
    }

    /// Toggles `# `, `## `, or `### ` heading prefix on the current/selected line(s).
    pub fn toggle_heading(&mut self, level: u8, body: &mut String) {
        self.finish_mouse_selection();
        self.push_undo(body);
        let target_prefix = match level {
            1 => "# ",
            2 => "## ",
            _ => "### ",
        };
        let (span_s, span_e) = self.expanded_selected_lines_range(body);
        let slice = &body[span_s..span_e];
        let mut transformed: Vec<String> = Vec::new();
        for line in slice.split('\n') {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix(target_prefix) {
                transformed.push(rest.to_string());
            } else {
                let stripped = trimmed
                    .strip_prefix("### ")
                    .or_else(|| trimmed.strip_prefix("## "))
                    .or_else(|| trimmed.strip_prefix("# "))
                    .unwrap_or(trimmed);
                transformed.push(format!("{target_prefix}{stripped}"));
            }
        }
        let replacement = transformed.join("\n");
        body.replace_range(span_s..span_e, &replacement);
        self.selection_anchor = None;
        self.cursor_index = span_s + replacement.len();
        self.scroll_caret_into_view = true;
    }

    /// Toggles `- ` bullet list prefix on the current/selected line(s).
    pub fn toggle_bullet_list(&mut self, body: &mut String) {
        self.finish_mouse_selection();
        self.push_undo(body);
        let (span_s, span_e) = self.expanded_selected_lines_range(body);
        let slice = &body[span_s..span_e];
        let lines: Vec<&str> = slice.split('\n').collect();
        let all_bullets = lines
            .iter()
            .filter(|l| !l.trim().is_empty())
            .all(|l| {
                let t = l.trim_start();
                t.starts_with("- ") || t.starts_with("* ") || t.starts_with("• ")
            })
            && lines.iter().any(|l| !l.trim().is_empty());

        let mut out: Vec<String> = Vec::with_capacity(lines.len());
        for line in lines {
            let t = line.trim_start();
            if all_bullets {
                let rest = t
                    .strip_prefix("- ")
                    .or_else(|| t.strip_prefix("* "))
                    .or_else(|| t.strip_prefix("• "))
                    .unwrap_or(t);
                out.push(rest.to_string());
            } else {
                let stripped = strip_any_list_marker(t);
                out.push(format!("- {stripped}"));
            }
        }
        let replacement = out.join("\n");
        body.replace_range(span_s..span_e, &replacement);
        self.selection_anchor = None;
        self.cursor_index = span_s + replacement.len();
        self.scroll_caret_into_view = true;
    }

    /// Toggles `1. ` numbered list prefix on the current/selected line(s).
    pub fn toggle_numbered_list(&mut self, body: &mut String) {
        self.finish_mouse_selection();
        self.push_undo(body);
        let (span_s, span_e) = self.expanded_selected_lines_range(body);
        let slice = &body[span_s..span_e];
        let lines: Vec<&str> = slice.split('\n').collect();
        let all_numbered = lines
            .iter()
            .filter(|l| !l.trim().is_empty())
            .all(|l| has_numbered_list_prefix(l.trim_start()))
            && lines.iter().any(|l| !l.trim().is_empty());

        let mut out: Vec<String> = Vec::with_capacity(lines.len());
        let mut seq = 1u32;
        for line in lines {
            let t = line.trim_start();
            if all_numbered {
                out.push(strip_any_list_marker(t).to_string());
            } else if t.is_empty() && out.len() > 0 {
                out.push(String::new());
            } else {
                let stripped = strip_any_list_marker(t);
                out.push(format!("{seq}. {stripped}"));
                seq = seq.saturating_add(1);
            }
        }
        let replacement = out.join("\n");
        body.replace_range(span_s..span_e, &replacement);
        self.selection_anchor = None;
        self.cursor_index = span_s + replacement.len();
        self.scroll_caret_into_view = true;
    }

    fn expanded_selected_lines_range(&self, body: &str) -> (usize, usize) {
        let cur = clamp_char_boundary(body, self.cursor_index);
        let (raw_s, raw_e) = self.selected_range(body).unwrap_or((cur, cur));
        let line_s = body[..raw_s].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_e = body[raw_e..]
            .find('\n')
            .map(|off| raw_e + off)
            .unwrap_or(body.len());
        (line_s, line_e)
    }
}

fn prev_word_pos(s: &str, idx: usize) -> usize {
    let mut i = prev_char_boundary(s, idx);
    while i > 0 && s[..i].chars().next_back().is_some_and(|c| c.is_whitespace()) {
        i = prev_char_boundary(s, i);
    }
    while i > 0 && s[..i].chars().next_back().is_some_and(|c| !c.is_whitespace()) {
        i = prev_char_boundary(s, i);
    }
    i
}

fn next_word_pos(s: &str, idx: usize) -> usize {
    let mut i = next_char_boundary(s, idx);
    while i < s.len() && s[i..].chars().next().is_some_and(|c| c.is_whitespace()) {
        i = next_char_boundary(s, i);
    }
    while i < s.len() && s[i..].chars().next().is_some_and(|c| !c.is_whitespace()) {
        i = next_char_boundary(s, i);
    }
    i
}

fn has_numbered_list_prefix(s: &str) -> bool {
    let dlen = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    dlen > 0 && s[dlen..].starts_with(". ")
}

fn strip_any_list_marker(s: &str) -> &str {
    for p in ["- ", "* ", "• ", "· "] {
        if let Some(rest) = s.strip_prefix(p) {
            return rest;
        }
    }
    let dlen = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if dlen > 0 && s[dlen..].starts_with(". ") {
        return &s[dlen + 2..];
    }
    s
}

/// Builds zero-byte-shift `HighlightStyle` runs over the raw Markdown + IME preedit buffer
/// so headings, bold, italic, code, HTML comments, bullets, preedit, and selection all render
/// richly while keeping UTF-8 cursor & mouse hit-testing 100% byte-accurate.
pub fn build_markdown_editor_highlights(
    display_text: &str,
    raw_cursor: usize,
    preedit_len: usize,
    selection: Option<(usize, usize)>,
    palette: &TdesktopThemePalette,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if display_text.is_empty() {
        return Vec::new();
    }
    let ob = palette.openbot_palette();
    let is_dark = palette.mode.is_dark();
    let before_end = clamp_char_boundary(display_text, raw_cursor);
    let preedit_end = clamp_char_boundary(display_text, before_end.saturating_add(preedit_len));

    let heading_fg: Hsla = if is_dark {
        rgb(0xFFFFFF).into()
    } else {
        rgb(0x0F172A).into()
    };
    let muted_syntax_fg: Hsla = ob.text_muted().into();
    let secondary_fg: Hsla = ob.text_secondary().into();
    let accent_fg: Hsla = ob.accent().into();
    let code_bg: Hsla = if is_dark {
        Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.08,
        }
        .into()
    } else {
        Rgba {
            r: 0.06,
            g: 0.09,
            b: 0.16,
            a: 0.07,
        }
        .into()
    };

    let mut layers: Vec<(u8, usize, usize, HighlightStyle)> = Vec::new();

    // 1. HTML comments `<!-- ... -->` (supports multi-line)
    let mut scan = 0usize;
    while let Some(rel_open) = display_text[scan..].find("<!--") {
        let cs = scan + rel_open;
        let after = cs + 4;
        let ce = display_text[after..]
            .find("-->")
            .map(|rel_close| after + rel_close + 3)
            .unwrap_or(display_text.len());
        let mut hs = HighlightStyle::default();
        hs.color = Some(muted_syntax_fg);
        hs.font_style = Some(FontStyle::Italic);
        layers.push((2, cs, ce, hs));
        scan = ce;
    }

    // 2. Per-line Markdown syntax (Headings, Blockquotes, List markers, Bold, Italic, Inline code)
    let mut line_offset = 0usize;
    for line in display_text.split('\n') {
        let line_len = line.len();
        let line_end = line_offset + line_len;
        let trimmed_start = line.trim_start();
        let lead_ws = line_len - trimmed_start.len();
        let content_start = line_offset + lead_ws;

        if let Some(hash_prefix) = ["### ", "## ", "# "]
            .into_iter()
            .find(|p| trimmed_start.starts_with(p))
        {
            let mut marker_hs = HighlightStyle::default();
            marker_hs.color = Some(muted_syntax_fg);
            marker_hs.font_weight = Some(FontWeight::BOLD);
            layers.push((
                1,
                content_start,
                content_start + hash_prefix.len(),
                marker_hs,
            ));

            let mut title_hs = HighlightStyle::default();
            title_hs.color = Some(heading_fg);
            title_hs.font_weight = Some(FontWeight::BOLD);
            layers.push((1, content_start + hash_prefix.len(), line_end, title_hs));
        } else if trimmed_start.starts_with("> ") {
            let mut q_hs = HighlightStyle::default();
            q_hs.color = Some(secondary_fg);
            q_hs.font_style = Some(FontStyle::Italic);
            layers.push((1, content_start, line_end, q_hs));
        } else {
            // List marker highlight (`- `, `* `, `• `, `1. `)
            let marker_bytes = ["- ", "* ", "• ", "· "]
                .into_iter()
                .find(|p| trimmed_start.starts_with(p))
                .map(str::len)
                .or_else(|| {
                    let d = trimmed_start
                        .bytes()
                        .take_while(|b| b.is_ascii_digit())
                        .count();
                    (d > 0 && trimmed_start[d..].starts_with(". ")).then_some(d + 2)
                });
            if let Some(mlen) = marker_bytes {
                let mut m_hs = HighlightStyle::default();
                m_hs.color = Some(accent_fg);
                m_hs.font_weight = Some(FontWeight::SEMIBOLD);
                layers.push((1, content_start, content_start + mlen, m_hs));
            }

            // Inline `code` spans
            let bytes = line.as_bytes();
            let mut idx = 0usize;
            while idx < line_len {
                if bytes[idx] == b'`' {
                    if let Some(rel_end) = line[idx + 1..].find('`') {
                        let span_s = line_offset + idx;
                        let span_e = line_offset + idx + 1 + rel_end + 1;
                        let mut c_hs = HighlightStyle::default();
                        c_hs.background_color = Some(code_bg);
                        c_hs.color = Some(heading_fg);
                        layers.push((1, span_s, span_e, c_hs));
                        idx += rel_end + 2;
                        continue;
                    }
                }
                // Inline `**bold**`
                if idx + 1 < line_len && bytes[idx] == b'*' && bytes[idx + 1] == b'*' {
                    if let Some(rel_end) = line[idx + 2..].find("**") {
                        if rel_end > 0 {
                            let span_s = line_offset + idx;
                            let span_e = line_offset + idx + 2 + rel_end + 2;
                            let mut b_hs = HighlightStyle::default();
                            b_hs.font_weight = Some(FontWeight::BOLD);
                            b_hs.color = Some(heading_fg);
                            layers.push((1, span_s, span_e, b_hs));
                            idx += rel_end + 4;
                            continue;
                        }
                    }
                }
                // Inline `*italic*` (not `- * ` bullet)
                if bytes[idx] == b'*'
                    && idx + 1 < line_len
                    && bytes[idx + 1] != b' '
                    && bytes[idx + 1] != b'*'
                {
                    if let Some(rel_end) = line[idx + 1..].find('*') {
                        if rel_end > 0 {
                            let span_s = line_offset + idx;
                            let span_e = line_offset + idx + 1 + rel_end + 1;
                            let mut i_hs = HighlightStyle::default();
                            i_hs.font_style = Some(FontStyle::Italic);
                            i_hs.color = Some(secondary_fg);
                            layers.push((1, span_s, span_e, i_hs));
                            idx += rel_end + 2;
                            continue;
                        }
                    }
                }
                idx += 1;
            }
        }

        line_offset = line_end + 1;
    }

    // 3. IME Preedit underline
    if preedit_end > before_end {
        let preedit_fg: Hsla = ob.text_secondary().into();
        let mut hs = HighlightStyle::default();
        hs.color = Some(preedit_fg);
        hs.underline = Some(UnderlineStyle {
            thickness: px(1.0),
            color: Some(preedit_fg),
            wavy: false,
        });
        layers.push((3, before_end, preedit_end, hs));
    }

    // 4. Selection highlight
    if let Some((raw_s, raw_e)) = selection {
        let map_raw = |raw: usize| -> usize {
            let shifted = if raw <= raw_cursor {
                raw
            } else {
                raw.saturating_add(preedit_len)
            };
            clamp_char_boundary(display_text, shifted)
        };
        let ds = map_raw(raw_s.min(raw_e));
        let de = map_raw(raw_s.max(raw_e));
        if ds < de {
            let accent = ob.accent();
            let sel_bg: Hsla = Rgba {
                r: accent.r,
                g: accent.g,
                b: accent.b,
                a: if is_dark { 0.42 } else { 0.26 },
            }
            .into();
            let mut hs = HighlightStyle::default();
            hs.background_color = Some(sel_bg);
            layers.push((4, ds, de, hs));
        }
    }

    if layers.is_empty() {
        return Vec::new();
    }

    let mut bounds = Vec::with_capacity(layers.len() * 2);
    for (_, s, e, _) in &layers {
        bounds.push(*s);
        bounds.push(*e);
    }
    bounds.sort_unstable();
    bounds.dedup();
    layers.sort_by_key(|(prio, _, _, _)| *prio);

    let mut out = Vec::new();
    for pair in bounds.windows(2) {
        let seg_s = pair[0];
        let seg_e = pair[1];
        if seg_s >= seg_e
            || !display_text.is_char_boundary(seg_s)
            || !display_text.is_char_boundary(seg_e)
        {
            continue;
        }
        let mut merged = HighlightStyle::default();
        let mut active = false;
        for (_, ls, le, hs) in &layers {
            if *ls <= seg_s && *le >= seg_e {
                active = true;
                if hs.color.is_some() {
                    merged.color = hs.color;
                }
                if hs.background_color.is_some() {
                    merged.background_color = hs.background_color;
                }
                if hs.font_weight.is_some() {
                    merged.font_weight = hs.font_weight;
                }
                if hs.font_style.is_some() {
                    merged.font_style = hs.font_style;
                }
                if hs.underline.is_some() {
                    merged.underline = hs.underline;
                }
            }
        }
        if active {
            out.push((seg_s..seg_e, merged));
        }
    }
    out
}

/// Custom GPUI text element for the right-sidebar Markdown editor with pixel-exact blinking
/// caret, IME preedit anchor tracking, auto-scroll caret into view, and mouse hit-testing.
struct SidePanelMarkdownTextElement {
    element_id: ElementId,
    text: StyledText,
    display_text: SharedString,
    raw_text_len: usize,
    raw_cursor: usize,
    preedit_len: usize,
    caret_display_byte: usize,
    is_focused: bool,
    show_caret: bool,
    caret_color: Rgba,
    scroll_handle: ScrollHandle,
    painted_layout: Rc<RefCell<Option<PaintedComposerTextLayout>>>,
    scroll_caret_into_view: bool,
}

impl IntoElement for SidePanelMarkdownTextElement {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for SidePanelMarkdownTextElement {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.element_id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.text.request_layout(None, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        self.text
            .prepaint(None, inspector_id, bounds, state, window, cx);
        *self.painted_layout.borrow_mut() = Some(PaintedComposerTextLayout {
            layout: self.text.layout().clone(),
            bounds,
            display_text: self.display_text.clone(),
            raw_cursor: self.raw_cursor,
            preedit_len: self.preedit_len,
            raw_text_len: self.raw_text_len,
        });

        let h = f32::from(bounds.size.height);
        if self.scroll_caret_into_view {
            let viewport = self.scroll_handle.bounds();
            let vp_h = f32::from(viewport.size.height);
            if vp_h > 1.0 && h > vp_h {
                let layout = self.text.layout();
                if let Some(caret_pos) = layout.position_for_index(self.caret_display_byte) {
                    let caret_rel_y = f32::from(caret_pos.y - bounds.origin.y);
                    let line_h = f32::from(layout.line_height()).max(22.0);
                    let cur_off = self.scroll_handle.offset();
                    let visible_top = -f32::from(cur_off.y);
                    let visible_bottom = visible_top + vp_h;
                    let pad = 28.0;
                    let mut next_off_y = f32::from(cur_off.y);
                    if caret_rel_y < visible_top + pad {
                        next_off_y = -(caret_rel_y - pad).max(0.0);
                    } else if caret_rel_y + line_h > visible_bottom - pad {
                        let max_scroll = (h - vp_h).max(0.0);
                        next_off_y = -((caret_rel_y + line_h + pad - vp_h).clamp(0.0, max_scroll));
                    }
                    if (next_off_y - f32::from(cur_off.y)).abs() > 0.5 {
                        self.scroll_handle
                            .set_offset(point(cur_off.x, px(next_off_y)));
                    }
                }
            }
        }
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let text_layout = self.text.layout().clone();
        window.set_cursor_style(CursorStyle::IBeam, hitbox);
        self.text
            .paint(None, inspector_id, bounds, &mut (), &mut (), window, cx);

        if self.is_focused || self.show_caret {
            let lh = f32::from(text_layout.line_height()).max(22.0);
            let fallback_caret_pos = if self.caret_display_byte == self.display_text.len()
                && self.display_text.ends_with('\n')
            {
                point(bounds.left(), (bounds.bottom() - px(lh)).max(bounds.top()))
            } else {
                bounds.origin
            };
            let caret_pos = text_layout
                .position_for_index(self.caret_display_byte)
                .unwrap_or(fallback_caret_pos);
            let caret_h = (lh - 3.0).max(17.0);
            let caret_y = caret_pos.y + px((lh - caret_h) * 0.5);
            let caret_x = caret_pos
                .x
                .min((bounds.right() - px(2.0)).max(bounds.left()))
                .max(bounds.left());

            if self.is_focused {
                let caret_anchor = Bounds::new(point(caret_x, caret_y), size(px(2.0), px(caret_h)));
                let preedit_anchor = if self.preedit_len > 0 {
                    let pre_pos = text_layout
                        .position_for_index(self.raw_cursor)
                        .unwrap_or(caret_pos);
                    let pre_x = pre_pos
                        .x
                        .min((bounds.right() - px(2.0)).max(bounds.left()))
                        .max(bounds.left());
                    let pre_y = pre_pos.y + px((lh - caret_h) * 0.5);
                    let pre_w = if (f32::from(pre_pos.y) - f32::from(caret_pos.y)).abs() < 1.0 {
                        (caret_x - pre_x).max(px(2.0))
                    } else {
                        (bounds.right() - pre_x).max(px(2.0))
                    };
                    Some(Bounds::new(point(pre_x, pre_y), size(pre_w, px(caret_h))))
                } else {
                    None
                };
                record_ime_caret_anchor(
                    window,
                    ImeAnchorKey::SidePanelEditor,
                    caret_anchor,
                    preedit_anchor,
                );
            }

            if self.show_caret && evaluate_and_schedule_caret_blink(window, cx, false) {
                window.paint_quad(fill(
                    Bounds::new(point(caret_x, caret_y), size(px(2.0), px(caret_h))),
                    self.caret_color,
                ));
            }
        }
    }
}

/// Renders clean read-only Markdown typography when the user switches to `阅读` (`Preview`) mode.
fn render_clean_markdown_preview(
    markdown: &str,
    pal: &TdesktopThemePalette,
    lang: &str,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let clean = fabushi_harness::strip_html_comments_for_prompt(markdown);
    if clean.trim().is_empty() {
        return div()
            .text_size(px(14.0))
            .italic()
            .text_color(ob.text_muted())
            .child(tr_str(
                lang,
                "文档当前为空，点击「编辑」即可添加 Markdown 内容。",
                "Document is empty. Click Edit to add Markdown content.",
            ))
            .into_any_element();
    }

    let mut col = div().w_full().flex().flex_col().gap(px(8.0));
    for line in clean.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            col = col.child(div().h(px(4.0)));
            continue;
        }
        if let Some(h1) = trimmed.strip_prefix("# ") {
            col = col.child(
                div()
                    .pt(px(4.0))
                    .pb(px(2.0))
                    .text_size(px(24.0))
                    .line_height(px(32.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(ob.text_primary())
                    .child(h1.trim().to_string()),
            );
        } else if let Some(h2) = trimmed.strip_prefix("## ") {
            col = col.child(
                div()
                    .pt(px(8.0))
                    .text_size(px(17.5))
                    .line_height(px(24.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(ob.text_primary())
                    .child(h2.trim().to_string()),
            );
        } else if let Some(h3) = trimmed.strip_prefix("### ") {
            col = col.child(
                div()
                    .pt(px(6.0))
                    .text_size(px(15.0))
                    .line_height(px(22.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(h3.trim().to_string()),
            );
        } else if let Some(quote) = trimmed.strip_prefix("> ") {
            col = col.child(
                div()
                    .pl(px(12.0))
                    .border_l_2()
                    .border_color(ob.border_strong_hairline())
                    .text_size(px(13.5))
                    .line_height(px(21.0))
                    .italic()
                    .text_color(ob.text_secondary())
                    .child(quote.trim().to_string()),
            );
        } else if let Some(bullet) = ["- ", "* ", "• ", "· "]
            .into_iter()
            .find_map(|p| trimmed.strip_prefix(p))
        {
            col = col.child(
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(14.0))
                            .line_height(px(23.0))
                            .text_color(ob.text_secondary())
                            .child("•"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(render_inline_markdown_spans(bullet.trim(), pal)),
                    ),
            );
        } else if trimmed.starts_with('*') && trimmed.ends_with('*') && trimmed.len() > 2 && !trimmed.starts_with("**") {
            col = col.child(
                div()
                    .text_size(px(14.0))
                    .line_height(px(22.0))
                    .italic()
                    .text_color(ob.text_secondary())
                    .child(trimmed[1..trimmed.len() - 1].to_string()),
            );
        } else {
            col = col.child(render_inline_markdown_spans(trimmed, pal));
        }
    }
    col.into_any_element()
}

fn render_inline_markdown_spans(text: &str, pal: &TdesktopThemePalette) -> AnyElement {
    let ob = pal.openbot_palette();
    let mut plain = String::with_capacity(text.len());
    let mut bold_ranges: Vec<Range<usize>> = Vec::new();
    let mut code_ranges: Vec<Range<usize>> = Vec::new();

    let mut rest = text;
    while !rest.is_empty() {
        if let Some(after_open) = rest.strip_prefix("**") {
            if let Some(close_idx) = after_open.find("**") {
                let start = plain.len();
                plain.push_str(&after_open[..close_idx]);
                bold_ranges.push(start..plain.len());
                rest = &after_open[close_idx + 2..];
                continue;
            }
        }
        if let Some(after_tick) = rest.strip_prefix('`') {
            if let Some(close_idx) = after_tick.find('`') {
                let start = plain.len();
                plain.push_str(&after_tick[..close_idx]);
                code_ranges.push(start..plain.len());
                rest = &after_tick[close_idx + 1..];
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        plain.push(ch);
        rest = &rest[ch.len_utf8()..];
    }

    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    for r in bold_ranges {
        if r.start < r.end {
            let mut hs = HighlightStyle::default();
            hs.font_weight = Some(FontWeight::BOLD);
            hs.color = Some(ob.text_primary().into());
            highlights.push((r, hs));
        }
    }
    for r in code_ranges {
        if r.start < r.end {
            let mut hs = HighlightStyle::default();
            hs.background_color = Some(ob.bg_control().into());
            hs.color = Some(ob.text_primary().into());
            highlights.push((r, hs));
        }
    }
    highlights.sort_by_key(|(r, _)| r.start);

    div()
        .text_size(px(14.0))
        .line_height(px(23.0))
        .text_color(ob.text_primary())
        .child(StyledText::new(plain).with_highlights(highlights))
        .into_any_element()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkdownToolbarCmd {
    Bold,
    Italic,
    H1,
    H2,
    H3,
    BulletList,
    NumberedList,
}

impl AppShell {
    /// Resolves a `FabushiBotSummaryDto` by `bot_user_id` (falling back to the active stage/inspector bot).
    pub(crate) fn resolve_bot_summary_for_markdown_doc(
        &self,
        bot_user_id: i64,
        cx: &App,
    ) -> Option<FabushiBotSummaryDto> {
        if bot_user_id > 0 {
            if let Some(found) = self
                .miniapps
                .fabushi_bots
                .iter()
                .find(|b| b.bot_user_id == bot_user_id)
            {
                return Some(found.clone());
            }
            if let Some(active) = self
                .active_fabushi_bot_for_fusion(cx)
                .filter(|b| b.bot_user_id == bot_user_id)
            {
                return Some(active);
            }
            let insp = self.inspector.read(cx);
            if insp.profile.is_bot && insp.profile.bot_id as i64 == bot_user_id {
                return Some(FabushiBotSummaryDto {
                    bot_user_id,
                    agent_id: format!("bot_{bot_user_id}"),
                    username: insp.profile.username.trim_start_matches('@').to_string(),
                    display_name: insp.profile.name.clone(),
                    title: "Fabushi Agent".to_string(),
                    description: insp.profile.bot_persona_prompt.clone(),
                    ..Default::default()
                });
            }
        }
        self.active_fabushi_bot_for_fusion(cx)
    }

    /// Opens (or activates if already open) the target bot's `SOUL.md` or `MEMORY.md`
    /// Markdown document inside a right-sidebar tab, matching Muse's side-by-side workflow.
    pub fn open_bot_markdown_doc_in_side_panel(
        &mut self,
        requested_bot_user_id: i64,
        doc_kind: BotMarkdownDocKind,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let Some(fab) = self.resolve_bot_summary_for_markdown_doc(requested_bot_user_id, cx) else {
            return;
        };
        let bot_user_id = fab.bot_user_id;
        let bot_name = if fab.display_name.trim().is_empty() {
            fab.agent_id.clone()
        } else {
            fab.display_name.clone()
        };
        let bot_handle = if fab.username.trim().is_empty() {
            String::new()
        } else if fab.username.starts_with('@') {
            fab.username.clone()
        } else {
            format!("@{}", fab.username.trim())
        };

        // Load (and seed if empty/legacy) from this bot's isolated HermesEngine first.
        let mut file_path: Option<String> = None;
        let mut has_local_engine = false;
        let content = if let Some(engine) = self.active_bot_hermes_engine(&fab) {
            has_local_engine = true;
            file_path = engine
                .memory()
                .doc_file_path(doc_kind)
                .map(|p| p.to_string_lossy().to_string());
            let fallback_persona = self
                .computers
                .bot_profiles
                .get(&(bot_user_id.max(0) as u64))
                .map(|p| p.persona_prompt.as_str())
                .filter(|s| !s.trim().is_empty())
                .or_else(|| (!fab.description.trim().is_empty()).then_some(fab.description.as_str()));
            match doc_kind {
                BotMarkdownDocKind::Soul => engine
                    .memory()
                    .ensure_soul_markdown_doc(
                        &bot_name,
                        (!bot_handle.is_empty()).then_some(bot_handle.as_str()),
                        fallback_persona,
                        is_zh,
                    )
                    .unwrap_or_else(|_| {
                        fabushi_harness::default_soul_markdown_template(
                            &bot_name,
                            (!bot_handle.is_empty()).then_some(bot_handle.as_str()),
                            fallback_persona,
                            is_zh,
                        )
                    }),
                BotMarkdownDocKind::Memory => engine
                    .memory()
                    .ensure_memory_markdown_doc(is_zh)
                    .unwrap_or_else(|_| fabushi_harness::default_memory_markdown_template(is_zh)),
            }
        } else {
            let insp_persona = self.inspector.read(cx).bot_draft_persona.clone();
            match doc_kind {
                BotMarkdownDocKind::Soul => fabushi_harness::ensure_soul_markdown_doc(
                    &insp_persona,
                    &bot_name,
                    (!bot_handle.is_empty()).then_some(bot_handle.as_str()),
                    (!fab.description.trim().is_empty()).then_some(fab.description.as_str()),
                    is_zh,
                ),
                BotMarkdownDocKind::Memory => {
                    fabushi_harness::default_memory_markdown_template(is_zh)
                }
            }
        };

        // 1. Check if this bot's doc tab is currently detached as a floating window.
        let existing_float_id = self
            .floating_tabs
            .windows
            .iter()
            .find_map(|w| match &w.content {
                crate::views::app_shell::shell_floating_tabs::FloatingTabContent::CustomTab(t) => t
                    .bot_doc
                    .as_ref()
                    .filter(|d| d.bot_user_id == bot_user_id && d.doc_kind == doc_kind)
                    .map(|_| w.id.clone()),
                _ => None,
            });
        if let Some(fid) = existing_float_id {
            if let Some(fw) = self
                .floating_tabs
                .windows
                .iter_mut()
                .find(|w| w.id == fid)
            {
                fw.collapsed = false;
                if let crate::views::app_shell::shell_floating_tabs::FloatingTabContent::CustomTab(
                    ref mut t,
                ) = fw.content
                {
                    if let Some(ref mut d) = t.bot_doc {
                        if !d.dirty {
                            t.body = content.clone();
                            t.doc_editor.clamp_to_body(&t.body);
                            d.last_synced_disk_content = content;
                        }
                    }
                }
            }
            self.floating_tabs.focused_custom_tab_window_id = Some(fid);
            self.bot_fusion.side_panel.custom_tab_editor_focused = true;
            self.blur_composer_for_side_doc_editor(cx);
            self.refresh_active_bot_fusion_snapshot(cx);
            cx.notify();
            return;
        }

        // 2. Reuse existing tab in right sidebar if already open for `(bot_user_id, doc_kind)`.
        let existing_tab_id = self
            .bot_fusion
            .side_panel
            .custom_tabs
            .iter()
            .find(|t| {
                t.bot_doc
                    .as_ref()
                    .is_some_and(|d| d.bot_user_id == bot_user_id && d.doc_kind == doc_kind)
            })
            .map(|t| t.id.clone());

        let active_tab_id = if let Some(tid) = existing_tab_id {
            if let Some(existing) = self
                .bot_fusion
                .side_panel
                .custom_tabs
                .iter_mut()
                .find(|t| t.id == tid)
            {
                if let Some(ref mut d) = existing.bot_doc {
                    d.bot_name = bot_name.clone();
                    d.bot_handle = bot_handle.clone();
                    if file_path.is_some() {
                        d.file_path = file_path.clone();
                    }
                    if !d.dirty && existing.body != content {
                        existing.body = content.clone();
                        existing.doc_editor.clamp_to_body(&existing.body);
                        d.last_synced_disk_content = content.clone();
                    }
                }
            }
            self.bot_fusion.side_panel.select_custom_tab(&tid);
            tid
        } else {
            self.bot_fusion.global_custom_tab_seq =
                self.bot_fusion.global_custom_tab_seq.saturating_add(1);
            let seq = self.bot_fusion.global_custom_tab_seq;
            self.bot_fusion.side_panel.custom_tab_seq =
                self.bot_fusion.side_panel.custom_tab_seq.max(seq);
            let id = format!(
                "bot-doc-{}-{}-{}",
                bot_user_id.max(0),
                doc_kind.slug(),
                seq
            );
            let now_ms = chrono::Utc::now().timestamp_millis();
            let mut tab = WorkspaceCustomTab::new(
                id.clone(),
                WorkspaceCustomTabKind::Page,
                seq,
                is_zh,
                String::new(),
            );
            tab.title = doc_kind.file_name().to_string();
            tab.body = content.clone();
            tab.doc_editor = SidePanelDocEditorRuntime::new(tab.body.len());
            tab.bot_doc = Some(BotBoundMarkdownDoc {
                bot_user_id,
                bot_name: bot_name.clone(),
                bot_handle: bot_handle.clone(),
                doc_kind,
                file_path,
                dirty: false,
                last_saved_at_ms: now_ms,
                last_synced_disk_content: content,
                preview_mode: false,
                more_menu_open: false,
            });
            self.bot_fusion.side_panel.custom_tabs.push(tab);
            self.bot_fusion.side_panel.select_custom_tab(&id);
            id
        };

        if let Some(ref bw) = self.browser_workspace {
            bw.update(cx, |w, wcx| {
                w.set_side_panel_preview_active(false, wcx);
            });
        }
        self.refresh_bot_doc_tab_titles();
        self.bot_fusion.side_panel.state.open = true;
        self.sync_unified_side_panel_flags(cx);
        self.bot_fusion.side_panel.custom_tab_editor_focused = true;
        self.bot_fusion.side_panel.new_tab_search_focused = false;
        self.floating_tabs.focused_custom_tab_window_id = None;
        self.blur_side_terminals(cx);
        self.blur_composer_for_side_doc_editor(cx);

        if !has_local_engine && bot_user_id > 0 {
            self.fetch_remote_bot_markdown_doc_into_tab(active_tab_id, bot_user_id as u64, doc_kind, cx);
        }

        self.refresh_active_bot_fusion_snapshot(cx);
        self.schedule_workspace_tab_session_save(cx);
        notify_caret_activity();
        cx.notify();
    }

    fn blur_composer_for_side_doc_editor(&mut self, cx: &mut Context<Self>) {
        self.clear_all_ime_preedits(cx);
        self.composer.update(cx, |c, ccx| {
            c.is_input_focused = false;
            c.finish_text_selection_drag();
            ccx.notify();
        });
    }

    /// Disambiguates right-sidebar tab strip labels (`SOUL.md` vs `SOUL.md · 宝典`)
    /// whenever multiple bots' documents of the same kind are open simultaneously.
    pub(crate) fn refresh_bot_doc_tab_titles(&mut self) {
        let mut soul_bots = std::collections::HashSet::new();
        let mut mem_bots = std::collections::HashSet::new();
        for t in &self.bot_fusion.side_panel.custom_tabs {
            if let Some(ref d) = t.bot_doc {
                match d.doc_kind {
                    BotMarkdownDocKind::Soul => {
                        soul_bots.insert(d.bot_user_id);
                    }
                    BotMarkdownDocKind::Memory => {
                        mem_bots.insert(d.bot_user_id);
                    }
                }
            }
        }
        let multi_soul = soul_bots.len() > 1;
        let multi_mem = mem_bots.len() > 1;
        for t in &mut self.bot_fusion.side_panel.custom_tabs {
            if let Some(ref d) = t.bot_doc {
                let need_suffix = match d.doc_kind {
                    BotMarkdownDocKind::Soul => multi_soul,
                    BotMarkdownDocKind::Memory => multi_mem,
                };
                t.title = if need_suffix && !d.bot_name.trim().is_empty() {
                    format!("{} · {}", d.doc_kind.file_name(), d.bot_name.trim())
                } else {
                    d.doc_kind.file_name().to_string()
                };
            }
        }
    }

    fn fetch_remote_bot_markdown_doc_into_tab(
        &mut self,
        tab_id: String,
        bot_id: u64,
        doc_kind: BotMarkdownDocKind,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let is_zh = self.active_lang_id().starts_with("zh");
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let c = fence.client.clone();
            let tok = fence.token.clone();
            let fetched: Result<String, String> = match doc_kind {
                BotMarkdownDocKind::Soul => {
                    let c_run = c.clone();
                    c.runtime()
                        .spawn(async move {
                            c_run
                                .hermes
                                .get_soul(&tok, Some(bot_id))
                                .await
                                .map(|dto| dto.content)
                                .map_err(|e| e.to_string())
                        })
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r)
                }
                BotMarkdownDocKind::Memory => {
                    let c_run = c.clone();
                    c.runtime()
                        .spawn(async move {
                            c_run
                                .hermes
                                .get_memory_for_bot(&tok, Some(bot_id))
                                .await
                                .map(|dto| dto.memory_markdown)
                                .map_err(|e| e.to_string())
                        })
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r)
                }
            };
            if let Ok(raw_remote) = fetched {
                let _ = weak.update(app, |shell, cx| {
                    if let Some(tab) = shell
                        .bot_fusion
                        .side_panel
                        .custom_tabs
                        .iter_mut()
                        .find(|t| t.id == tab_id)
                    {
                        if let Some(ref mut d) = tab.bot_doc {
                            if !d.dirty && !raw_remote.trim().is_empty() {
                                let normalized = match doc_kind {
                                    BotMarkdownDocKind::Soul => {
                                        fabushi_harness::ensure_soul_markdown_doc(
                                            &raw_remote,
                                            &d.bot_name,
                                            (!d.bot_handle.is_empty())
                                                .then_some(d.bot_handle.as_str()),
                                            None,
                                            is_zh,
                                        )
                                    }
                                    BotMarkdownDocKind::Memory => {
                                        fabushi_harness::ensure_memory_markdown_doc(&raw_remote, is_zh)
                                    }
                                };
                                tab.body = normalized.clone();
                                tab.doc_editor.cursor_index = tab.body.len();
                                tab.doc_editor.selection_anchor = None;
                                d.last_synced_disk_content = normalized;
                                cx.notify();
                            }
                        }
                    }
                });
            }
        })
        .detach();
    }

    /// Persists edits made in the currently active (or specified) `SOUL.md` / `MEMORY.md` tab
    /// directly to the bot's isolated `HermesEngine` Markdown file, reloads session snapshots,
    /// updates runtime persona policies, and syncs remotely when connected.
    pub fn save_active_custom_tab_if_bot_doc(&mut self, show_toast: bool, cx: &mut Context<Self>) {
        let Some(tab_id) = self.active_editable_custom_tab().map(|t| t.id.clone()) else {
            return;
        };
        self.save_custom_tab_if_bot_doc(&tab_id, show_toast, cx);
    }

    pub fn save_custom_tab_if_bot_doc(
        &mut self,
        tab_id: &str,
        show_toast: bool,
        cx: &mut Context<Self>,
    ) {
        let extracted = self.find_custom_tab_mut_anywhere(tab_id).and_then(|t| {
            let doc = t.bot_doc.as_ref()?.clone();
            Some((doc, t.body.clone()))
        });
        let Some((doc, content)) = extracted else {
            return;
        };

        let max_chars = doc.doc_kind.max_chars();
        let char_count = content.chars().count();
        if char_count > max_chars {
            let is_zh = self.active_lang_id().starts_with("zh");
            let msg = if is_zh {
                format!(
                    "{} 超出最大长度限制（{char_count}/{max_chars} 字）",
                    doc.doc_kind.file_name()
                )
            } else {
                format!(
                    "{} exceeds maximum length ({char_count}/{max_chars} chars)",
                    doc.doc_kind.file_name()
                )
            };
            self.show_non_chat_toast(msg, 2600, cx);
            return;
        }

        let fab_opt = self.resolve_bot_summary_for_markdown_doc(doc.bot_user_id, cx);
        let mut save_ok = true;
        let mut save_err: Option<String> = None;

        if let Some(ref fab) = fab_opt {
            if let Some(engine) = self.active_bot_hermes_engine(fab) {
                match doc.doc_kind {
                    BotMarkdownDocKind::Soul => {
                        if let Err(err) = engine.memory().write_soul_raw(&content) {
                            save_ok = false;
                            save_err = Some(err.to_string());
                        } else {
                            // Ensure stale `BotRuntimePolicy.persona_override` never shadows `SOUL.md`.
                            if doc.bot_user_id > 0 {
                                let bid_u64 = doc.bot_user_id as u64;
                                let mut policy =
                                    self.resolve_effective_bot_runtime_policy(doc.bot_user_id);
                                if policy.persona_override.is_some() {
                                    policy.persona_override = None;
                                    if let Ok(saved) = self
                                        .ensure_fabushi_harness()
                                        .bot_policies()
                                        .save(bid_u64, policy)
                                    {
                                        self.apply_bot_runtime_policy_to_local_host(
                                            doc.bot_user_id,
                                            &saved,
                                            false,
                                        );
                                    }
                                }
                            }
                            self.inspector.update(cx, |insp, icx| {
                                let same_bot = insp
                                    .active_fabushi_bot
                                    .as_ref()
                                    .is_some_and(|b| b.bot_user_id == doc.bot_user_id)
                                    || (insp.profile.is_bot
                                        && insp.profile.bot_id as i64 == doc.bot_user_id);
                                if same_bot {
                                    insp.bot_draft_persona = content.clone();
                                    insp.profile.bot_persona_prompt = content.clone();
                                    icx.notify();
                                }
                            });
                            self.record_bot_activity(
                                &doc.bot_user_id.to_string(),
                                fabushi_harness::BotActivityKind::Memory,
                                "Persona Updated",
                                format!("Updated {} ({} chars)", doc.doc_kind.file_name(), char_count),
                                fabushi_harness::BotActivityStatus::Completed,
                                Some("SOUL.md".to_string()),
                            );
                        }
                    }
                    BotMarkdownDocKind::Memory => {
                        if let Err(err) = engine.memory().write_memory_markdown_doc(&content) {
                            save_ok = false;
                            save_err = Some(err.to_string());
                        } else {
                            self.record_bot_activity(
                                &doc.bot_user_id.to_string(),
                                fabushi_harness::BotActivityKind::Memory,
                                "Memory Updated",
                                format!("Updated {} ({} chars)", doc.doc_kind.file_name(), char_count),
                                fabushi_harness::BotActivityStatus::Completed,
                                Some("MEMORY.md".to_string()),
                            );
                        }
                    }
                }
            }
        }

        if !save_ok {
            if let Some(err) = save_err {
                let is_zh = self.active_lang_id().starts_with("zh");
                let msg = if is_zh {
                    format!("保存 {} 失败：{err}", doc.doc_kind.file_name())
                } else {
                    format!("Failed to save {}: {err}", doc.doc_kind.file_name())
                };
                self.show_non_chat_toast(msg, 2600, cx);
            }
            return;
        }

        let now_ms = chrono::Utc::now().timestamp_millis();
        if let Some(tab) = self.find_custom_tab_mut_anywhere(tab_id) {
            if let Some(ref mut d) = tab.bot_doc {
                d.dirty = false;
                d.last_saved_at_ms = now_ms;
                d.last_synced_disk_content = content.clone();
            }
        }

        // Non-blocking remote server sync when authenticated and targeting a valid bot ID.
        if doc.bot_user_id > 0 {
            self.spawn_remote_bot_markdown_doc_sync(
                doc.bot_user_id as u64,
                doc.bot_name.clone(),
                doc.doc_kind,
                content,
                cx,
            );
        }

        if show_toast {
            let is_zh = self.active_lang_id().starts_with("zh");
            let msg = if is_zh {
                format!("已保存 {}（{}）", doc.doc_kind.file_name(), doc.bot_name)
            } else {
                format!("Saved {} ({})", doc.doc_kind.file_name(), doc.bot_name)
            };
            self.show_non_chat_toast(msg, 1800, cx);
        }

        self.refresh_active_bot_fusion_snapshot(cx);
        self.schedule_workspace_tab_session_save(cx);
        cx.notify();
    }

    fn spawn_remote_bot_markdown_doc_sync(
        &mut self,
        bot_id: u64,
        bot_name: String,
        doc_kind: BotMarkdownDocKind,
        content: String,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let c = fence.client.clone();
            let tok = fence.token.clone();
            let epoch = fence.client_epoch;
            match doc_kind {
                BotMarkdownDocKind::Soul => {
                    let soul_dto = HermesSoulDto {
                        bot_id: Some(bot_id),
                        chat_id: None,
                        persona_name: bot_name,
                        content: content.clone(),
                        system_prompt: Some(content.clone()),
                        welcome_message: None,
                        model: None,
                        updated_at_ms: chrono::Utc::now().timestamp_millis(),
                    };
                    let req = UpdateBotComputerRequest {
                        persona_prompt: Some(content),
                        ..Default::default()
                    };
                    let c_run = c.clone();
                    let _ = c
                        .runtime()
                        .spawn(async move {
                            let _ = c_run.hermes.save_soul(&tok, &soul_dto).await;
                            let _ = c_run
                                .update_bot_computer_profile_with_token(&tok, epoch, bot_id, &req)
                                .await;
                        })
                        .await;
                }
                BotMarkdownDocKind::Memory => {
                    let c_run = c.clone();
                    let _ = c
                        .runtime()
                        .spawn(async move {
                            let _ = c_run
                                .hermes
                                .save_memory_for_bot(&tok, Some(bot_id), &content, None)
                                .await;
                        })
                        .await;
                }
            }
        })
        .detach();
    }

    /// Synchronizes clean open `SOUL.md` / `MEMORY.md` tabs whenever the bot's engine updates
    /// its own memory or persona during a conversation turn.
    pub(crate) fn sync_open_bot_markdown_doc_tabs_from_engine(
        &mut self,
        bot_user_id: i64,
        bot_name: &str,
        bot_handle: &str,
        is_zh: bool,
        engine: &gpui_telegram_agent::hermes::HermesEngine,
    ) {
        let read_live = |kind: BotMarkdownDocKind| -> Option<String> {
            match kind {
                BotMarkdownDocKind::Soul => {
                    if engine.memory().has_soul() {
                        engine.memory().read_soul_raw().ok().map(|raw| {
                            fabushi_harness::ensure_soul_markdown_doc(
                                &raw,
                                bot_name,
                                (!bot_handle.is_empty()).then_some(bot_handle),
                                None,
                                is_zh,
                            )
                        })
                    } else {
                        None
                    }
                }
                BotMarkdownDocKind::Memory => engine.memory().read(
                    gpui_telegram_agent::hermes::memory::MemoryTarget::Memory,
                )
                .ok()
                .filter(|r| !r.raw.trim().is_empty())
                .map(|r| fabushi_harness::ensure_memory_markdown_doc(&r.raw, is_zh)),
            }
        };

        for tab in &mut self.bot_fusion.side_panel.custom_tabs {
            if let Some(ref mut d) = tab.bot_doc {
                if d.bot_user_id == bot_user_id && !d.dirty {
                    if let Some(live) = read_live(d.doc_kind) {
                        if live != d.last_synced_disk_content && live != tab.body {
                            tab.body = live.clone();
                            tab.doc_editor.clamp_to_body(&tab.body);
                            d.last_synced_disk_content = live;
                        }
                    }
                }
            }
        }
        for fw in &mut self.floating_tabs.windows {
            if let crate::views::app_shell::shell_floating_tabs::FloatingTabContent::CustomTab(
                ref mut tab,
            ) = fw.content
            {
                if let Some(ref mut d) = tab.bot_doc {
                    if d.bot_user_id == bot_user_id && !d.dirty {
                        if let Some(live) = read_live(d.doc_kind) {
                            if live != d.last_synced_disk_content && live != tab.body {
                                tab.body = live.clone();
                                tab.doc_editor.clamp_to_body(&tab.body);
                                d.last_synced_disk_content = live;
                            }
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn find_custom_tab_mut_anywhere(
        &mut self,
        tab_id: &str,
    ) -> Option<&mut WorkspaceCustomTab> {
        if let Some(tab) = self
            .bot_fusion
            .side_panel
            .custom_tabs
            .iter_mut()
            .find(|t| t.id == tab_id)
        {
            return Some(tab);
        }
        for fw in &mut self.floating_tabs.windows {
            if let crate::views::app_shell::shell_floating_tabs::FloatingTabContent::CustomTab(
                ref mut tab,
            ) = fw.content
            {
                if tab.id == tab_id {
                    return Some(tab);
                }
            }
        }
        None
    }

    pub fn apply_side_doc_toolbar_cmd(
        &mut self,
        tab_id: &str,
        cmd: MarkdownToolbarCmd,
        cx: &mut Context<Self>,
    ) {
        self.clear_all_ime_preedits(cx);
        let mut is_bot_doc = false;
        if let Some(tab) = self.find_custom_tab_mut_anywhere(tab_id) {
            if let Some(ref mut d) = tab.bot_doc {
                d.preview_mode = false;
                d.more_menu_open = false;
                d.dirty = true;
                is_bot_doc = true;
            }
            match cmd {
                MarkdownToolbarCmd::Bold => tab.doc_editor.toggle_bold(&mut tab.body),
                MarkdownToolbarCmd::Italic => tab.doc_editor.toggle_italic(&mut tab.body),
                MarkdownToolbarCmd::H1 => tab.doc_editor.toggle_heading(1, &mut tab.body),
                MarkdownToolbarCmd::H2 => tab.doc_editor.toggle_heading(2, &mut tab.body),
                MarkdownToolbarCmd::H3 => tab.doc_editor.toggle_heading(3, &mut tab.body),
                MarkdownToolbarCmd::BulletList => tab.doc_editor.toggle_bullet_list(&mut tab.body),
                MarkdownToolbarCmd::NumberedList => {
                    tab.doc_editor.toggle_numbered_list(&mut tab.body)
                }
            }
        }
        self.bot_fusion.side_panel.custom_tab_editor_focused = true;
        notify_caret_activity();
        if is_bot_doc {
            self.save_custom_tab_if_bot_doc(tab_id, false, cx);
        } else {
            self.schedule_workspace_tab_session_save(cx);
        }
        cx.notify();
    }

    pub fn tidy_bot_memory_doc_tab(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let mut outcome_opt = None;
        if let Some(tab) = self.find_custom_tab_mut_anywhere(tab_id) {
            let outcome = fabushi_harness::tidy_memory_markdown(&tab.body, is_zh);
            tab.doc_editor.push_undo(&tab.body);
            tab.body = outcome.markdown.clone();
            tab.doc_editor.clamp_to_body(&tab.body);
            if let Some(ref mut d) = tab.bot_doc {
                d.more_menu_open = false;
                d.dirty = true;
            }
            outcome_opt = Some(outcome);
        }
        if let Some(outcome) = outcome_opt {
            self.save_custom_tab_if_bot_doc(tab_id, false, cx);
            let msg = if is_zh {
                format!(
                    "记忆文档已整理：保留 {} 条，合并清理 {} 条重复/空项",
                    outcome.entries_after, outcome.duplicates_removed
                )
            } else {
                format!(
                    "Memory tidied: {} entries kept, {} duplicates cleaned",
                    outcome.entries_after, outcome.duplicates_removed
                )
            };
            self.show_non_chat_toast(msg, 2200, cx);
            cx.notify();
        }
    }

    pub fn reload_bot_markdown_doc_tab_from_disk(
        &mut self,
        tab_id: &str,
        show_toast: bool,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let Some(doc) = self
            .find_custom_tab_mut_anywhere(tab_id)
            .and_then(|t| t.bot_doc.clone())
        else {
            return;
        };
        let Some(fab) = self.resolve_bot_summary_for_markdown_doc(doc.bot_user_id, cx) else {
            return;
        };
        let Some(engine) = self.active_bot_hermes_engine(&fab) else {
            return;
        };
        let fresh = match doc.doc_kind {
            BotMarkdownDocKind::Soul => engine
                .memory()
                .ensure_soul_markdown_doc(
                    &doc.bot_name,
                    (!doc.bot_handle.is_empty()).then_some(doc.bot_handle.as_str()),
                    None,
                    is_zh,
                )
                .ok(),
            BotMarkdownDocKind::Memory => engine.memory().ensure_memory_markdown_doc(is_zh).ok(),
        };
        if let Some(markdown) = fresh {
            if let Some(tab) = self.find_custom_tab_mut_anywhere(tab_id) {
                tab.doc_editor.push_undo(&tab.body);
                tab.body = markdown.clone();
                tab.doc_editor.clamp_to_body(&tab.body);
                if let Some(ref mut d) = tab.bot_doc {
                    d.dirty = false;
                    d.more_menu_open = false;
                    d.last_synced_disk_content = markdown;
                }
            }
            if show_toast {
                self.enqueue_localized_toast(
                    "已从磁盘重新加载最新文档",
                    "Reloaded latest document from disk",
                    1600,
                    cx,
                );
            }
            self.refresh_active_bot_fusion_snapshot(cx);
            cx.notify();
        }
    }

    pub fn reset_bot_markdown_doc_tab_to_template(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let Some(doc) = self
            .find_custom_tab_mut_anywhere(tab_id)
            .and_then(|t| t.bot_doc.clone())
        else {
            return;
        };
        let tpl = match doc.doc_kind {
            BotMarkdownDocKind::Soul => fabushi_harness::default_soul_markdown_template(
                &doc.bot_name,
                (!doc.bot_handle.is_empty()).then_some(doc.bot_handle.as_str()),
                None,
                is_zh,
            ),
            BotMarkdownDocKind::Memory => fabushi_harness::default_memory_markdown_template(is_zh),
        };
        if let Some(tab) = self.find_custom_tab_mut_anywhere(tab_id) {
            tab.doc_editor.push_undo(&tab.body);
            tab.body = tpl;
            tab.doc_editor.cursor_index = tab.body.len();
            tab.doc_editor.selection_anchor = None;
            if let Some(ref mut d) = tab.bot_doc {
                d.more_menu_open = false;
                d.preview_mode = false;
                d.dirty = true;
            }
        }
        self.save_custom_tab_if_bot_doc(tab_id, true, cx);
    }

    /// Renders the Muse-aligned Markdown document editor tab (`SOUL.md`, `MEMORY.md`, and `Page`).
    pub(crate) fn render_side_panel_markdown_page_tab(
        &mut self,
        tab: &WorkspaceCustomTab,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let is_dark = pal.mode.is_dark();
        let is_zh = lang.starts_with("zh");
        let tab_id = tab.id.clone();
        let is_active_focused = self.bot_fusion.side_panel.custom_tab_editor_focused
            && self
                .active_editable_custom_tab()
                .is_some_and(|active| active.id == tab.id);

        let bot_doc_opt = tab.bot_doc.clone();
        let preview_mode = bot_doc_opt.as_ref().is_some_and(|d| d.preview_mode);
        let more_menu_open = bot_doc_opt.as_ref().is_some_and(|d| d.more_menu_open);

        let header_title = bot_doc_opt
            .as_ref()
            .map(|d| d.doc_kind.file_name().to_string())
            .unwrap_or_else(|| tab.title.clone());

        // Formatting button helper (`B`, `I`, `H1`, `H2`, `H3`, Bullet, Ordered)
        let fmt_btn = |id_suffix: &'static str,
                       label: &'static str,
                       bold: bool,
                       italic: bool,
                       cmd: MarkdownToolbarCmd,
                       tid: String,
                       cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(format!("md-fmt-{id_suffix}-{tid}")))
                .cursor_pointer()
                .h(px(26.0))
                .min_w(px(26.0))
                .px(px(6.0))
                .rounded(px(6.0))
                .hover(|s| s.bg(ob.bg_control_hover()))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.5))
                .when(bold, |el| el.font_weight(FontWeight::BOLD))
                .when(!bold, |el| el.font_weight(FontWeight::MEDIUM))
                .when(italic, |el| el.italic())
                .text_color(ob.text_secondary())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.apply_side_doc_toolbar_cmd(&tid, cmd, cx);
                    }),
                )
                .child(label)
        };

        let divider = || {
            div()
                .w(px(1.0))
                .h(px(14.0))
                .mx(px(3.0))
                .bg(ob.border_hairline())
        };

        let fmt_cluster = div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .child(fmt_btn(
                "bold",
                "B",
                true,
                false,
                MarkdownToolbarCmd::Bold,
                tab_id.clone(),
                cx,
            ))
            .child(fmt_btn(
                "italic",
                "I",
                false,
                true,
                MarkdownToolbarCmd::Italic,
                tab_id.clone(),
                cx,
            ))
            .child(divider())
            .child(fmt_btn(
                "h1",
                "H1",
                false,
                false,
                MarkdownToolbarCmd::H1,
                tab_id.clone(),
                cx,
            ))
            .child(fmt_btn(
                "h2",
                "H2",
                false,
                false,
                MarkdownToolbarCmd::H2,
                tab_id.clone(),
                cx,
            ))
            .child(fmt_btn(
                "h3",
                "H3",
                false,
                false,
                MarkdownToolbarCmd::H3,
                tab_id.clone(),
                cx,
            ))
            .child(divider())
            .child(fmt_btn(
                "ul",
                "• ≡",
                false,
                false,
                MarkdownToolbarCmd::BulletList,
                tab_id.clone(),
                cx,
            ))
            .child(fmt_btn(
                "ol",
                "1. ≡",
                false,
                false,
                MarkdownToolbarCmd::NumberedList,
                tab_id.clone(),
                cx,
            ));

        // Right toolbar actions
        let right_actions = if let Some(ref doc) = bot_doc_opt {
            let tid_tidy = tab_id.clone();
            let tid_mode = tab_id.clone();
            let tid_more = tab_id.clone();
            let is_mem = doc.doc_kind == BotMarkdownDocKind::Memory;
            let status_label = if doc.dirty {
                tr_str(lang, "未保存", "Unsaved")
            } else {
                tr_str(lang, "已保存", "Saved")
            };
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(status_label),
                )
                .when(is_mem, |row| {
                    row.child(
                        div()
                            .id(SharedString::from(format!("md-doc-tidy-{tid_tidy}")))
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(3.5))
                            .rounded(px(6.0))
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_secondary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.tidy_bot_memory_doc_tab(&tid_tidy, cx);
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Sparkles,
                                12.0,
                                ob.text_secondary(),
                            ))
                            .child(tr_str(lang, "整理", "Tidy")),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!("md-doc-preview-toggle-{tid_mode}")))
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.5))
                        .rounded(px(6.0))
                        .bg(if preview_mode {
                            ob.bg_control_active()
                        } else {
                            ob.bg_control()
                        })
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(t) = this.find_custom_tab_mut_anywhere(&tid_mode) {
                                    if let Some(ref mut d) = t.bot_doc {
                                        d.preview_mode = !d.preview_mode;
                                        d.more_menu_open = false;
                                    }
                                }
                                cx.notify();
                            }),
                        )
                        .child(if preview_mode {
                            tr_str(lang, "编辑", "Edit")
                        } else {
                            tr_str(lang, "阅读", "Read")
                        }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("md-doc-more-{tid_more}")))
                        .cursor_pointer()
                        .w(px(26.0))
                        .h(px(26.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(t) = this.find_custom_tab_mut_anywhere(&tid_more) {
                                    if let Some(ref mut d) = t.bot_doc {
                                        d.more_menu_open = !d.more_menu_open;
                                    }
                                }
                                cx.notify();
                            }),
                        )
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::MoreHorizontal,
                            14.0,
                            ob.text_secondary(),
                        )),
                )
                .into_any_element()
        } else {
            div()
                .id("custom-tab-send-to-chat")
                .cursor_pointer()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(7.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .hover(|s| s.bg(ob.bg_control_hover()))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ob.text_primary())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.send_active_custom_tab_to_chat(cx);
                    }),
                )
                .child(tr_str(lang, "发送到对话", "Send to Chat"))
                .into_any_element()
        };

        let toolbar = div()
            .min_h(px(42.0))
            .px(px(14.0))
            .py(px(5.0))
            .flex_shrink_0()
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .child(openbot_stage_icon(
                        OpenBotStageIcon::PanelLeft,
                        14.0,
                        ob.text_secondary(),
                    ))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(header_title),
                    )
                    .when_some(
                        bot_doc_opt
                            .as_ref()
                            .filter(|d| !d.bot_name.trim().is_empty()),
                        |row, d| {
                            row.child(
                                div()
                                    .px(px(6.5))
                                    .py(px(1.5))
                                    .rounded(px(5.0))
                                    .bg(ob.bg_control())
                                    .text_size(px(11.0))
                                    .text_color(ob.text_secondary())
                                    .child(d.bot_name.clone()),
                            )
                        },
                    ),
            )
            .child(fmt_cluster)
            .child(right_actions);

        // Optional `···` dropdown popover for `SOUL.md` / `MEMORY.md`
        let more_menu_el = if more_menu_open {
            let tid_save = tab_id.clone();
            let tid_reload = tab_id.clone();
            let tid_copy = tab_id.clone();
            let tid_reset = tab_id.clone();
            let body_for_copy = tab.body.clone();
            let file_path_hint = bot_doc_opt
                .as_ref()
                .and_then(|d| d.file_path.clone())
                .filter(|p| !p.is_empty());

            let menu_row = |id_str: String,
                            label: String,
                            danger: bool,
                            handler: Box<
                dyn Fn(&mut Self, &MouseDownEvent, &mut Window, &mut Context<Self>),
            >| {
                div()
                    .id(SharedString::from(id_str))
                    .cursor_pointer()
                    .w_full()
                    .px(px(10.0))
                    .py(px(6.5))
                    .rounded(px(6.0))
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .text_size(px(12.0))
                    .text_color(if danger {
                        ob.danger()
                    } else {
                        ob.text_primary()
                    })
                    .on_mouse_down(MouseButton::Left, cx.listener(handler))
                    .child(label)
            };

            Some(
                div()
                    .id("md-doc-more-popover")
                    .occlude()
                    .absolute()
                    .top(px(44.0))
                    .right(px(14.0))
                    .w(px(210.0))
                    .p(px(5.0))
                    .rounded(px(10.0))
                    .bg(ob.bg_surface_raised())
                    .border_1()
                    .border_color(ob.border_strong_hairline())
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(menu_row(
                        format!("md-menu-save-{tid_save}"),
                        tr_str(lang, "立即保存 (⌘S)", "Save Now (⌘S)").to_string(),
                        false,
                        Box::new(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(t) = this.find_custom_tab_mut_anywhere(&tid_save) {
                                if let Some(ref mut d) = t.bot_doc {
                                    d.more_menu_open = false;
                                }
                            }
                            this.save_custom_tab_if_bot_doc(&tid_save, true, cx);
                        }),
                    ))
                    .child(menu_row(
                        format!("md-menu-reload-{tid_reload}"),
                        tr_str(lang, "从磁盘重新加载", "Reload from Disk").to_string(),
                        false,
                        Box::new(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.reload_bot_markdown_doc_tab_from_disk(&tid_reload, true, cx);
                        }),
                    ))
                    .child(menu_row(
                        format!("md-menu-copy-{tid_copy}"),
                        tr_str(lang, "复制全文 Markdown", "Copy Markdown").to_string(),
                        false,
                        Box::new(move |this, _, _, cx| {
                            cx.stop_propagation();
                            cx.write_to_clipboard(ClipboardItem::new_string(body_for_copy.clone()));
                            if let Some(t) = this.find_custom_tab_mut_anywhere(&tid_copy) {
                                if let Some(ref mut d) = t.bot_doc {
                                    d.more_menu_open = false;
                                }
                            }
                            this.enqueue_localized_toast(
                                "已复制 Markdown 全文",
                                "Copied Markdown to clipboard",
                                1500,
                                cx,
                            );
                            cx.notify();
                        }),
                    ))
                    .child(menu_row(
                        format!("md-menu-reset-{tid_reset}"),
                        tr_str(lang, "重置为初始模板", "Reset to Starter Template").to_string(),
                        true,
                        Box::new(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.reset_bot_markdown_doc_tab_to_template(&tid_reset, cx);
                        }),
                    ))
                    .when_some(file_path_hint, |col, path_str| {
                        col.child(
                            div()
                                .mt(px(3.0))
                                .pt(px(5.0))
                                .px(px(8.0))
                                .pb(px(3.0))
                                .border_t_1()
                                .border_color(ob.border_hairline())
                                .text_size(px(10.5))
                                .text_color(ob.text_muted())
                                .truncate()
                                .child(path_str),
                        )
                    }),
            )
        } else {
            None
        };

        // Muse "About this file." non-file header banner
        let about_banner = bot_doc_opt.as_ref().map(|doc| {
            let (lead, body_note) =
                fabushi_harness::about_bot_markdown_doc_note(doc.doc_kind, &doc.bot_name, is_zh);
            let bar_color: Rgba = if is_dark {
                Rgba {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.22,
                }
            } else {
                Rgba {
                    r: 0.08,
                    g: 0.10,
                    b: 0.16,
                    a: 0.20,
                }
            };
            let full_note = format!("{lead} {body_note}");
            let mut lead_hs = HighlightStyle::default();
            lead_hs.font_weight = Some(FontWeight::BOLD);
            lead_hs.font_style = Some(FontStyle::Italic);
            lead_hs.color = Some(ob.text_primary().into());

            let mut body_hs = HighlightStyle::default();
            body_hs.font_style = Some(FontStyle::Italic);
            body_hs.color = Some(ob.text_secondary().into());

            let runs = vec![
                (0..lead.len(), lead_hs),
                (lead.len()..full_note.len(), body_hs),
            ];
            div()
                .id("bot-markdown-about-banner")
                .w_full()
                .mb(px(16.0))
                .pl(px(14.0))
                .py(px(2.0))
                .border_l_2()
                .border_color(bar_color)
                .text_size(px(13.0))
                .line_height(px(20.5))
                .child(StyledText::new(full_note).with_highlights(runs))
        });

        // Build the interactive Markdown editor or clean reading preview
        let content_area = if preview_mode {
            let tid_click = tab_id.clone();
            div()
                .id("bot-markdown-preview-surface")
                .w_full()
                .min_h(px(260.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        if ev.click_count >= 2 {
                            cx.stop_propagation();
                            if let Some(t) = this.find_custom_tab_mut_anywhere(&tid_click) {
                                if let Some(ref mut d) = t.bot_doc {
                                    d.preview_mode = false;
                                }
                            }
                            this.bot_fusion.side_panel.custom_tab_editor_focused = true;
                            notify_caret_activity();
                            cx.notify();
                        }
                    }),
                )
                .child(render_clean_markdown_preview(&tab.body, pal, lang))
                .into_any_element()
        } else {
            let raw_text = &tab.body;
            let raw_cursor = clamp_char_boundary(raw_text, tab.doc_editor.cursor_index);
            let preedit = if is_active_focused {
                self.ime.ime_preedit.as_deref().unwrap_or("")
            } else {
                ""
            };
            let preedit_len = preedit.len();
            let mut display_buf = String::with_capacity(raw_text.len() + preedit_len);
            display_buf.push_str(&raw_text[..raw_cursor]);
            display_buf.push_str(preedit);
            display_buf.push_str(&raw_text[raw_cursor..]);

            let is_placeholder = display_buf.is_empty();
            let placeholder_str = if bot_doc_opt.is_some() {
                tr_str(
                    lang,
                    "在此输入或修改 Markdown 内容…",
                    "Type or edit Markdown content here…",
                )
            } else if is_active_focused {
                tr_str(
                    lang,
                    "开始输入页面笔记或 Markdown 文档内容…",
                    "Start typing your page notes or Markdown…",
                )
            } else {
                tr_str(
                    lang,
                    "点击此处开始撰写页面笔记或 Markdown 文档…",
                    "Click here to start writing…",
                )
            };

            let display_shared: SharedString = if is_placeholder {
                SharedString::from(placeholder_str.to_string())
            } else {
                SharedString::from(display_buf)
            };

            let selection = if is_active_focused {
                tab.doc_editor.selected_range(raw_text)
            } else {
                None
            };
            let highlights = if is_placeholder {
                Vec::new()
            } else {
                build_markdown_editor_highlights(
                    display_shared.as_ref(),
                    raw_cursor,
                    preedit_len,
                    selection,
                    pal,
                )
            };
            let caret_display_byte = if is_placeholder {
                0
            } else {
                raw_cursor + preedit_len
            };
            let show_caret = is_active_focused && selection.is_none();

            let styled = StyledText::new(display_shared.clone()).with_highlights(highlights);
            let text_el = SidePanelMarkdownTextElement {
                element_id: ElementId::Name(SharedString::from(format!(
                    "side-md-editor-text-{}",
                    tab.id
                ))),
                text: styled,
                display_text: display_shared,
                raw_text_len: raw_text.len(),
                raw_cursor,
                preedit_len,
                caret_display_byte,
                is_focused: is_active_focused,
                show_caret,
                caret_color: ob.accent(),
                scroll_handle: tab.doc_editor.scroll_handle.clone(),
                painted_layout: tab.doc_editor.painted_layout.clone(),
                scroll_caret_into_view: tab.doc_editor.scroll_caret_into_view,
            };

            div()
                .w_full()
                .min_h(px(320.0))
                .pb(px(64.0))
                .text_size(px(14.5))
                .line_height(px(23.5))
                .text_color(if is_placeholder {
                    ob.text_muted()
                } else {
                    ob.text_primary()
                })
                .child(text_el)
                .into_any_element()
        };

        let scroll_handle = tab.doc_editor.scroll_handle.clone();
        let painted_for_down = tab.doc_editor.painted_layout.clone();
        let painted_for_move = tab.doc_editor.painted_layout.clone();
        let tid_down = tab_id.clone();
        let tid_move = tab_id.clone();
        let tid_up = tab_id.clone();

        div()
            .relative()
            .flex_1()
            .w_full()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .child(toolbar)
            .child(
                div()
                    .id("custom-page-editor-area")
                    .flex_1()
                    .w_full()
                    .min_h(px(0.0))
                    .px(px(28.0))
                    .py(px(24.0))
                    .track_scroll(&scroll_handle)
                    .overflow_y_scroll()
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            notify_caret_activity();
                            this.blur_side_terminals(cx);
                            this.blur_composer_for_side_doc_editor(cx);
                            let float_win_id =
                                this.floating_tabs.windows.iter().find_map(|w| match &w.content {
                                    crate::views::app_shell::shell_floating_tabs::FloatingTabContent::CustomTab(
                                        ft,
                                    ) if ft.id == tid_down => Some(w.id.clone()),
                                    _ => None,
                                });
                            this.floating_tabs.focused_custom_tab_window_id = float_win_id;
                            this.bot_fusion.side_panel.custom_tab_editor_focused = true;
                            this.bot_fusion.side_panel.new_tab_search_focused = false;

                            let byte_opt = painted_for_down
                                .borrow()
                                .as_ref()
                                .map(|p| p.raw_byte_for_position(ev.position, false));
                            if let Some(t) = this.find_custom_tab_mut_anywhere(&tid_down) {
                                if let Some(ref mut d) = t.bot_doc {
                                    d.more_menu_open = false;
                                }
                                let target_byte = byte_opt.unwrap_or(t.body.len());
                                t.doc_editor.begin_mouse_selection(
                                    &t.body,
                                    target_byte,
                                    ev.click_count,
                                    ev.modifiers.shift,
                                );
                                t.doc_editor.scroll_caret_into_view = false;
                            }
                            cx.notify();
                        }),
                    )
                    .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                        let is_dragging = this
                            .find_custom_tab_mut_anywhere(&tid_move)
                            .is_some_and(|t| t.doc_editor.dragging_selection.get());
                        if !is_dragging {
                            return;
                        }
                        if ev.pressed_button != Some(MouseButton::Left) {
                            if let Some(t) = this.find_custom_tab_mut_anywhere(&tid_move) {
                                t.doc_editor.finish_mouse_selection();
                            }
                            cx.notify();
                            return;
                        }
                        let byte_opt = painted_for_move
                            .borrow()
                            .as_ref()
                            .map(|p| p.raw_byte_for_position(ev.position, false));
                        if let Some(byte_idx) = byte_opt {
                            if let Some(t) = this.find_custom_tab_mut_anywhere(&tid_move) {
                                if t.doc_editor.update_mouse_selection(&t.body, byte_idx) {
                                    cx.notify();
                                }
                            }
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(t) = this.find_custom_tab_mut_anywhere(&tid_up) {
                                if t.doc_editor.dragging_selection.get() {
                                    t.doc_editor.finish_mouse_selection();
                                    cx.notify();
                                }
                            }
                        }),
                    )
                    .child(
                        div()
                            .w_full()
                            .max_w(px(680.0))
                            .mx_auto()
                            .flex()
                            .flex_col()
                            .when_some(about_banner, |col, b| col.child(b))
                            .when(bot_doc_opt.is_none(), |col| {
                                col.child(
                                    div()
                                        .mb(px(12.0))
                                        .text_size(px(22.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(ob.text_primary())
                                        .child(tab.title.clone()),
                                )
                            })
                            .child(content_area),
                    ),
            )
            .when_some(more_menu_el, |root, menu| root.child(menu))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn doc_editor_runtime_markdown_formatting_selection_undo_and_smart_list_enter() {
        let mut body = String::from("# MEMORY.md\n\n## Preferences\n- 偏好简洁回答");
        let mut ed = SidePanelDocEditorRuntime::new(body.len());

        // Smart Enter after `- 偏好简洁回答` auto-continues `\n- `
        assert!(ed.insert_smart_newline(&mut body));
        assert!(body.ends_with("\n- "));
        assert!(ed.insert_text(&mut body, "喜欢 Rust 零拷贝架构"));
        assert!(body.ends_with("- 喜欢 Rust 零拷贝架构"));

        // Pressing Enter once creates `\n- `, pressing Enter again on empty `- ` exits list
        assert!(ed.insert_smart_newline(&mut body));
        assert!(body.ends_with("\n- "));
        assert!(ed.insert_smart_newline(&mut body));
        assert!(!body.ends_with("- "));

        // Select word "Rust" and toggle Bold (`**Rust**`) then unwrap Bold (`Rust`)
        let rust_pos = body.find("Rust").expect("Rust present");
        ed.selection_anchor = Some(rust_pos);
        ed.cursor_index = rust_pos + 4;
        ed.toggle_bold(&mut body);
        assert!(body.contains("**Rust**"));
        ed.toggle_bold(&mut body);
        assert!(!body.contains("**Rust**"));
        assert!(body.contains("Rust"));

        // Undo & Redo roundtrip
        let snapshot_before_undo = body.clone();
        assert!(ed.undo(&mut body));
        assert!(body.contains("**Rust**"));
        assert!(ed.redo(&mut body));
        assert_eq!(body, snapshot_before_undo);

        // Heading toggle on a fresh line
        ed.cursor_index = body.len();
        ed.selection_anchor = None;
        ed.insert_text(&mut body, "Custom Section");
        ed.toggle_heading(2, &mut body);
        assert!(body.ends_with("## Custom Section"));
        ed.toggle_heading(2, &mut body);
        assert!(body.ends_with("Custom Section"));
    }

    #[std::prelude::v1::test]
    fn markdown_highlights_preserve_utf8_char_boundaries_with_cjk_comments_and_selection() {
        let mut pal = TdesktopThemePalette::default();
        pal.mode = crate::theme::TdesktopThemeMode::Night;

        let md = "# SOUL.md\n<!-- 注释内容 -->\n- **真诚帮忙**，*拒绝客套*，`fabushi_harness`";
        let sel_s = md.find("真诚").unwrap();
        let sel_e = sel_s + "真诚帮忙".len();
        let runs = build_markdown_editor_highlights(md, sel_e, 0, Some((sel_s, sel_e)), &pal);
        assert!(!runs.is_empty());
        for (range, _) in &runs {
            assert!(md.is_char_boundary(range.start));
            assert!(md.is_char_boundary(range.end));
            assert!(range.start < range.end);
        }
    }
}
