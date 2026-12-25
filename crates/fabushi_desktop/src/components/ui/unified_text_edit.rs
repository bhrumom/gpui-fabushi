//! Unified text editing, cursor navigation, selection, undo/redo, mouse hit-testing,
//! and per-App GPUI state registry shared across ALL desktop text input widgets.
//!
//! Eliminates behavioral drift between the main chat composer, browser floating bot dock,
//! browser address/find/inspector inputs, search bars, settings fields, and modals:
//! every unified text input automatically gets identical Cmd/Ctrl+A/C/X/V/Z, Shift/Alt/Cmd
//! arrow navigation, mouse click-to-caret, double-click word, triple-click line/all,
//! window-level mouse drag selection, and UTF-16 IME range replacement.

use std::collections::HashMap;
use std::ops::Range;

use gpui::{App, Global, Pixels, ShapedLine, UTF16Selection, px};

use crate::components::ui::{ImeAnchorKey, sanitize_paste_text, utf16_len, utf16_offset_to_utf8};
use crate::views::composer::editor_state::{
    clamp_char_boundary, line_range_at, next_char_boundary, prev_char_boundary,
};
use crate::views::stage::selectable_text::word_range_at;

/// Maximum undo snapshots retained per unified input field.
const MAX_UNDO_HISTORY: usize = 100;

/// Active pointer-drag selection granularity.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TextDragMode {
    #[default]
    None,
    Char,
    Word(Range<usize>),
    Line(Range<usize>),
}

/// Pure, window-independent cursor, selection, horizontal scroll, drag, and undo/redo
/// engine shared by all unified single-line and multi-line inputs.
#[derive(Debug, Clone, Default)]
pub struct UnifiedTextEditState {
    pub cursor_byte: usize,
    pub selection_anchor: Option<usize>,
    pub scroll_x: f32,
    pub drag_mode: TextDragMode,
    pub is_dragging: bool,
    pub last_text: String,
    pub undo_stack: Vec<(String, usize)>,
    pub redo_stack: Vec<(String, usize)>,
    pub click_origin_seq: u64,
    pub last_scroll_caret: Option<(usize, usize)>,
}

/// Read-only snapshot consumed during element paint.
#[derive(Debug, Clone, PartialEq)]
pub struct UnifiedInputSnapshot {
    pub cursor_byte: usize,
    pub selected_range: Option<Range<usize>>,
    pub scroll_x: f32,
    pub is_dragging: bool,
    pub caret_moved_since_scroll: bool,
}

/// Result of applying a Cmd/Ctrl shortcut to a unified text buffer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UnifiedShortcutOutcome {
    pub handled: bool,
    pub mutated: bool,
    pub write_clipboard: Option<String>,
}

/// Result of applying a non-character navigation or edit key to a unified text buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UnifiedKeyOutcome {
    pub handled: bool,
    pub mutated: bool,
}

fn prev_word_boundary(s: &str, idx: usize) -> usize {
    let mut i = prev_char_boundary(s, idx);
    while i > 0 && s[..i].chars().next_back().is_some_and(char::is_whitespace) {
        i = prev_char_boundary(s, i);
    }
    while i > 0 && s[..i].chars().next_back().is_some_and(|c| !c.is_whitespace()) {
        i = prev_char_boundary(s, i);
    }
    i
}

fn next_word_boundary(s: &str, idx: usize) -> usize {
    let mut i = next_char_boundary(s, idx);
    while i < s.len() && s[i..].chars().next().is_some_and(char::is_whitespace) {
        i = next_char_boundary(s, i);
    }
    while i < s.len() && s[i..].chars().next().is_some_and(|c| !c.is_whitespace()) {
        i = next_char_boundary(s, i);
    }
    i
}

impl UnifiedTextEditState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Synchronizes state with external buffer mutations (e.g. submit, tab/field switch, clear).
    /// When the text changed outside this state, resets caret to end and clears stale selection.
    pub fn reconcile(&mut self, current_text: &str) {
        if self.last_text != current_text {
            self.last_text.clear();
            self.last_text.push_str(current_text);
            self.cursor_byte = current_text.len();
            self.selection_anchor = None;
            self.drag_mode = TextDragMode::None;
            self.is_dragging = false;
            self.scroll_x = 0.0;
            self.last_scroll_caret = None;
            self.undo_stack.clear();
            self.redo_stack.clear();
            return;
        }
        self.clamp_indices(current_text);
    }

    pub fn clamp_indices(&mut self, text: &str) {
        self.cursor_byte = clamp_char_boundary(text, self.cursor_byte);
        if let Some(anc) = self.selection_anchor {
            let clamped = clamp_char_boundary(text, anc);
            if clamped == self.cursor_byte && !self.is_dragging {
                self.selection_anchor = None;
            } else {
                self.selection_anchor = Some(clamped);
            }
        }
    }

    fn sync_after_edit(&mut self, text: &str) {
        self.last_text.clear();
        self.last_text.push_str(text);
        self.cursor_byte = clamp_char_boundary(text, self.cursor_byte);
        if let Some(anc) = self.selection_anchor {
            let clamped = clamp_char_boundary(text, anc);
            self.selection_anchor = (clamped != self.cursor_byte).then_some(clamped);
        }
    }

    fn push_undo(&mut self, text: &str) {
        let cur = clamp_char_boundary(text, self.cursor_byte);
        let snap = (text.to_string(), cur);
        if self.undo_stack.last() != Some(&snap) {
            self.undo_stack.push(snap);
            if self.undo_stack.len() > MAX_UNDO_HISTORY {
                self.undo_stack.remove(0);
            }
            self.redo_stack.clear();
        }
    }

    pub fn selected_range(&self, text: &str) -> Option<Range<usize>> {
        let cur = clamp_char_boundary(text, self.cursor_byte);
        self.selection_anchor.and_then(|raw_anc| {
            let anc = clamp_char_boundary(text, raw_anc);
            if anc == cur {
                None
            } else {
                Some(anc.min(cur)..anc.max(cur))
            }
        })
    }

    pub fn selected_text<'a>(&self, text: &'a str) -> Option<&'a str> {
        self.selected_range(text).and_then(|r| text.get(r))
    }

    pub fn is_reversed(&self, text: &str) -> bool {
        let cur = clamp_char_boundary(text, self.cursor_byte);
        self.selection_anchor
            .is_some_and(|anc| clamp_char_boundary(text, anc) > cur)
    }

    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
        self.drag_mode = TextDragMode::None;
        self.is_dragging = false;
    }

    pub fn select_all(&mut self, text: &str) -> bool {
        self.reconcile(text);
        self.drag_mode = TextDragMode::None;
        self.is_dragging = false;
        if text.is_empty() {
            self.selection_anchor = None;
            self.cursor_byte = 0;
            return false;
        }
        self.selection_anchor = Some(0);
        self.cursor_byte = text.len();
        true
    }

    pub fn begin_mouse_selection(
        &mut self,
        text: &str,
        byte_idx: usize,
        click_count: usize,
        shift: bool,
        multiline: bool,
    ) {
        self.reconcile(text);
        let target = clamp_char_boundary(text, byte_idx);
        if shift {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(clamp_char_boundary(text, self.cursor_byte));
            }
            self.cursor_byte = target;
            self.is_dragging = true;
            self.drag_mode = TextDragMode::Char;
            return;
        }
        match click_count {
            2 => {
                let r = word_range_at(text, target);
                self.selection_anchor = (r.start != r.end).then_some(r.start);
                self.cursor_byte = r.end;
                self.is_dragging = true;
                self.drag_mode = TextDragMode::Word(r);
            }
            n if n >= 3 => {
                let r = if multiline {
                    line_range_at(text, target)
                } else {
                    0..text.len()
                };
                self.selection_anchor = (r.start != r.end).then_some(r.start);
                self.cursor_byte = r.end;
                self.is_dragging = true;
                self.drag_mode = TextDragMode::Line(r);
            }
            _ => {
                self.selection_anchor = Some(target);
                self.cursor_byte = target;
                self.is_dragging = true;
                self.drag_mode = TextDragMode::Char;
            }
        }
    }

    pub fn update_mouse_selection(&mut self, text: &str, byte_idx: usize, multiline: bool) -> bool {
        if !self.is_dragging {
            return false;
        }
        if self.last_text != text {
            self.reconcile(text);
            return false;
        }
        let target = clamp_char_boundary(text, byte_idx);
        let prev = (self.selection_anchor, self.cursor_byte);
        match &self.drag_mode {
            TextDragMode::None => return false,
            TextDragMode::Char => {
                if self.selection_anchor.is_none() {
                    self.selection_anchor = Some(target);
                }
                self.cursor_byte = target;
            }
            TextDragMode::Word(origin) => {
                let cur_word = word_range_at(text, target);
                if cur_word.start < origin.start {
                    self.selection_anchor = Some(origin.end);
                    self.cursor_byte = cur_word.start;
                } else {
                    self.selection_anchor = Some(origin.start);
                    self.cursor_byte = cur_word.end;
                }
            }
            TextDragMode::Line(origin) => {
                let cur_line = if multiline {
                    line_range_at(text, target)
                } else {
                    0..text.len()
                };
                if cur_line.start < origin.start {
                    self.selection_anchor = Some(origin.end);
                    self.cursor_byte = cur_line.start;
                } else {
                    self.selection_anchor = Some(origin.start);
                    self.cursor_byte = cur_line.end;
                }
            }
        }
        prev != (self.selection_anchor, self.cursor_byte)
    }

    pub fn finish_mouse_selection(&mut self) -> bool {
        let was_dragging = self.is_dragging;
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        if self.selection_anchor == Some(self.cursor_byte) {
            self.selection_anchor = None;
        }
        was_dragging
    }

    pub fn move_left(&mut self, text: &str, extend_selection: bool, by_word: bool) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        let prev = (self.cursor_byte, self.selection_anchor);
        let cur = clamp_char_boundary(text, self.cursor_byte);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            if let Some(r) = self.selected_range(text) {
                self.cursor_byte = r.start;
                self.selection_anchor = None;
                return prev != (self.cursor_byte, self.selection_anchor);
            }
            self.selection_anchor = None;
        }
        self.cursor_byte = if by_word {
            prev_word_boundary(text, cur)
        } else {
            prev_char_boundary(text, cur)
        };
        if self.selection_anchor == Some(self.cursor_byte) {
            self.selection_anchor = None;
        }
        prev != (self.cursor_byte, self.selection_anchor)
    }

    pub fn move_right(&mut self, text: &str, extend_selection: bool, by_word: bool) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        let prev = (self.cursor_byte, self.selection_anchor);
        let cur = clamp_char_boundary(text, self.cursor_byte);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            if let Some(r) = self.selected_range(text) {
                self.cursor_byte = r.end;
                self.selection_anchor = None;
                return prev != (self.cursor_byte, self.selection_anchor);
            }
            self.selection_anchor = None;
        }
        self.cursor_byte = if by_word {
            next_word_boundary(text, cur)
        } else {
            next_char_boundary(text, cur)
        };
        if self.selection_anchor == Some(self.cursor_byte) {
            self.selection_anchor = None;
        }
        prev != (self.cursor_byte, self.selection_anchor)
    }

    pub fn move_home(&mut self, text: &str, extend_selection: bool) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        let prev = (self.cursor_byte, self.selection_anchor);
        let cur = clamp_char_boundary(text, self.cursor_byte);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            self.selection_anchor = None;
        }
        self.cursor_byte = 0;
        if self.selection_anchor == Some(self.cursor_byte) {
            self.selection_anchor = None;
        }
        prev != (self.cursor_byte, self.selection_anchor)
    }

    pub fn move_end(&mut self, text: &str, extend_selection: bool) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        let prev = (self.cursor_byte, self.selection_anchor);
        let cur = clamp_char_boundary(text, self.cursor_byte);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            self.selection_anchor = None;
        }
        self.cursor_byte = text.len();
        if self.selection_anchor == Some(self.cursor_byte) {
            self.selection_anchor = None;
        }
        prev != (self.cursor_byte, self.selection_anchor)
    }

    pub fn move_line_start(&mut self, text: &str, extend_selection: bool) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        let prev = (self.cursor_byte, self.selection_anchor);
        let cur = clamp_char_boundary(text, self.cursor_byte);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            self.selection_anchor = None;
        }
        let line_start = text[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0);
        self.cursor_byte = line_start;
        if self.selection_anchor == Some(self.cursor_byte) {
            self.selection_anchor = None;
        }
        prev != (self.cursor_byte, self.selection_anchor)
    }

    pub fn move_line_end(&mut self, text: &str, extend_selection: bool) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        let prev = (self.cursor_byte, self.selection_anchor);
        let cur = clamp_char_boundary(text, self.cursor_byte);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            self.selection_anchor = None;
        }
        let line_end = text[cur..]
            .find('\n')
            .map(|off| cur + off)
            .unwrap_or(text.len());
        self.cursor_byte = line_end;
        if self.selection_anchor == Some(self.cursor_byte) {
            self.selection_anchor = None;
        }
        prev != (self.cursor_byte, self.selection_anchor)
    }

    pub fn move_up(&mut self, text: &str, extend_selection: bool) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        let prev = (self.cursor_byte, self.selection_anchor);
        let cur = clamp_char_boundary(text, self.cursor_byte);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            self.selection_anchor = None;
        }
        let line_start = text[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0);
        if line_start == 0 {
            self.cursor_byte = 0;
        } else {
            let col_chars = text[line_start..cur].chars().count();
            let prev_line_end = line_start - 1;
            let prev_line_start = text[..prev_line_end].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let prev_line = &text[prev_line_start..prev_line_end];
            let byte_off = prev_line
                .char_indices()
                .nth(col_chars)
                .map(|(i, _)| i)
                .unwrap_or(prev_line.len());
            self.cursor_byte = prev_line_start + byte_off;
        }
        if self.selection_anchor == Some(self.cursor_byte) {
            self.selection_anchor = None;
        }
        prev != (self.cursor_byte, self.selection_anchor)
    }

    pub fn move_down(&mut self, text: &str, extend_selection: bool) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        let prev = (self.cursor_byte, self.selection_anchor);
        let cur = clamp_char_boundary(text, self.cursor_byte);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            self.selection_anchor = None;
        }
        let line_start = text[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let col_chars = text[line_start..cur].chars().count();
        if let Some(rel_nl) = text[cur..].find('\n') {
            let next_line_start = cur + rel_nl + 1;
            let next_line_end = text[next_line_start..]
                .find('\n')
                .map(|off| next_line_start + off)
                .unwrap_or(text.len());
            let next_line = &text[next_line_start..next_line_end];
            let byte_off = next_line
                .char_indices()
                .nth(col_chars)
                .map(|(i, _)| i)
                .unwrap_or(next_line.len());
            self.cursor_byte = next_line_start + byte_off;
        } else {
            self.cursor_byte = text.len();
        }
        if self.selection_anchor == Some(self.cursor_byte) {
            self.selection_anchor = None;
        }
        prev != (self.cursor_byte, self.selection_anchor)
    }

    pub fn insert_text(&mut self, text: &mut String, insertion: &str) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        let sel = self.selected_range(text);
        if insertion.is_empty() && sel.is_none() {
            return false;
        }
        self.push_undo(text);
        if let Some(r) = sel {
            text.replace_range(r.clone(), insertion);
            self.cursor_byte = r.start + insertion.len();
            self.selection_anchor = None;
        } else {
            let cur = clamp_char_boundary(text, self.cursor_byte);
            text.insert_str(cur, insertion);
            self.cursor_byte = cur + insertion.len();
        }
        self.sync_after_edit(text);
        true
    }

    pub fn replace_utf8_range(
        &mut self,
        text: &mut String,
        start: usize,
        end: usize,
        replacement: &str,
    ) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        let s = clamp_char_boundary(text, start);
        let e = clamp_char_boundary(text, end).max(s);
        if s == e && replacement.is_empty() {
            return false;
        }
        self.push_undo(text);
        text.replace_range(s..e, replacement);
        self.cursor_byte = s + replacement.len();
        self.selection_anchor = None;
        self.sync_after_edit(text);
        true
    }

    pub fn backspace(&mut self, text: &mut String, by_word: bool) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        if let Some(r) = self.selected_range(text) {
            self.push_undo(text);
            text.replace_range(r.clone(), "");
            self.cursor_byte = r.start;
            self.selection_anchor = None;
            self.sync_after_edit(text);
            return true;
        }
        let cur = clamp_char_boundary(text, self.cursor_byte);
        if cur == 0 {
            return false;
        }
        let prev = if by_word {
            prev_word_boundary(text, cur)
        } else {
            prev_char_boundary(text, cur)
        };
        if prev >= cur {
            return false;
        }
        self.push_undo(text);
        text.replace_range(prev..cur, "");
        self.cursor_byte = prev;
        self.selection_anchor = None;
        self.sync_after_edit(text);
        true
    }

    pub fn delete_forward(&mut self, text: &mut String, by_word: bool) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        if let Some(r) = self.selected_range(text) {
            self.push_undo(text);
            text.replace_range(r.clone(), "");
            self.cursor_byte = r.start;
            self.selection_anchor = None;
            self.sync_after_edit(text);
            return true;
        }
        let cur = clamp_char_boundary(text, self.cursor_byte);
        if cur >= text.len() {
            return false;
        }
        let next = if by_word {
            next_word_boundary(text, cur)
        } else {
            next_char_boundary(text, cur)
        };
        if next <= cur {
            return false;
        }
        self.push_undo(text);
        text.replace_range(cur..next, "");
        self.cursor_byte = cur;
        self.selection_anchor = None;
        self.sync_after_edit(text);
        true
    }

    pub fn delete_to_line_start(&mut self, text: &mut String) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        if self.selected_range(text).is_some() {
            return self.backspace(text, false);
        }
        let cur = clamp_char_boundary(text, self.cursor_byte);
        if cur == 0 {
            return false;
        }
        let line_start = text[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let delete_from = if line_start == cur {
            prev_char_boundary(text, cur)
        } else {
            line_start
        };
        if delete_from >= cur {
            return false;
        }
        self.push_undo(text);
        text.replace_range(delete_from..cur, "");
        self.cursor_byte = delete_from;
        self.selection_anchor = None;
        self.sync_after_edit(text);
        true
    }

    pub fn cut_selection(&mut self, text: &mut String) -> Option<String> {
        self.reconcile(text);
        let selected = self.selected_text(text)?.to_string();
        self.backspace(text, false);
        Some(selected)
    }

    pub fn undo(&mut self, text: &mut String) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        if let Some((prev_buf, prev_cur)) = self.undo_stack.pop() {
            let cur = clamp_char_boundary(text, self.cursor_byte);
            self.redo_stack.push((text.clone(), cur));
            *text = prev_buf;
            self.cursor_byte = clamp_char_boundary(text, prev_cur);
            self.selection_anchor = None;
            self.sync_after_edit(text);
            return true;
        }
        false
    }

    pub fn redo(&mut self, text: &mut String) -> bool {
        self.reconcile(text);
        self.is_dragging = false;
        self.drag_mode = TextDragMode::None;
        if let Some((next_buf, next_cur)) = self.redo_stack.pop() {
            let cur = clamp_char_boundary(text, self.cursor_byte);
            self.undo_stack.push((text.clone(), cur));
            *text = next_buf;
            self.cursor_byte = clamp_char_boundary(text, next_cur);
            self.selection_anchor = None;
            self.sync_after_edit(text);
            return true;
        }
        false
    }

    /// Applies an IME `replace_text_in_range(range_utf16, raw_text)` mutation uniformly,
    /// honoring explicit UTF-16 ranges, preedit offset stripping, and empty-string deletion.
    pub fn apply_ime_replace(
        &mut self,
        text: &mut String,
        range_utf16: Option<Range<usize>>,
        raw_text: &str,
        preedit_before: Option<&str>,
        allow_newlines: bool,
    ) -> bool {
        self.reconcile(text);
        let clean = sanitize_paste_text(raw_text, allow_newlines);
        let pre_len_u16 = preedit_before
            .filter(|p| !p.is_empty())
            .map_or(0, utf16_len);
        let was_composing = pre_len_u16 > 0;
        let cur = clamp_char_boundary(text, self.cursor_byte);
        let marked_start_u16 = utf16_len(&text[..cur]);

        if let Some(r16) = range_utf16 {
            let s16 = strip_marked_utf16_offset(r16.start, marked_start_u16, pre_len_u16);
            let e16 = strip_marked_utf16_offset(r16.end, marked_start_u16, pre_len_u16).max(s16);
            let s = utf16_offset_to_utf8(text, s16);
            let e = utf16_offset_to_utf8(text, e16).max(s);
            if s < e || !clean.is_empty() {
                return self.replace_utf8_range(text, s, e, &clean);
            }
            if !was_composing && clean.is_empty() && self.selected_range(text).is_some() {
                return self.backspace(text, false);
            }
            return false;
        }

        if clean.is_empty() {
            if !was_composing && self.selected_range(text).is_some() {
                return self.backspace(text, false);
            }
            return false;
        }

        self.insert_text(text, &clean)
    }

    pub fn apply_shortcut(
        &mut self,
        text: &mut String,
        key: &str,
        is_shift: bool,
        masked: bool,
        allow_newlines: bool,
        clipboard_text: Option<&str>,
    ) -> UnifiedShortcutOutcome {
        self.reconcile(text);
        let key_lower = key.to_ascii_lowercase();
        match key_lower.as_str() {
            "a" if !is_shift => {
                self.select_all(text);
                UnifiedShortcutOutcome {
                    handled: true,
                    mutated: false,
                    write_clipboard: None,
                }
            }
            "c" if !is_shift => {
                if masked {
                    return UnifiedShortcutOutcome {
                        handled: self.selected_range(text).is_some(),
                        mutated: false,
                        write_clipboard: None,
                    };
                }
                if let Some(sel) = self.selected_text(text).map(str::to_string) {
                    UnifiedShortcutOutcome {
                        handled: true,
                        mutated: false,
                        write_clipboard: Some(sel),
                    }
                } else {
                    UnifiedShortcutOutcome::default()
                }
            }
            "x" if !is_shift => {
                if masked {
                    return UnifiedShortcutOutcome {
                        handled: true,
                        mutated: false,
                        write_clipboard: None,
                    };
                }
                if let Some(cut) = self.cut_selection(text) {
                    UnifiedShortcutOutcome {
                        handled: true,
                        mutated: true,
                        write_clipboard: Some(cut),
                    }
                } else {
                    UnifiedShortcutOutcome {
                        handled: true,
                        mutated: false,
                        write_clipboard: None,
                    }
                }
            }
            "v" => {
                let mut mutated = false;
                if let Some(raw) = clipboard_text {
                    let clean = sanitize_paste_text(raw, allow_newlines);
                    if !clean.is_empty() {
                        mutated = self.insert_text(text, &clean);
                    }
                }
                UnifiedShortcutOutcome {
                    handled: true,
                    mutated,
                    write_clipboard: None,
                }
            }
            "z" | "y" => {
                let do_redo = key_lower == "y" || is_shift;
                let mutated = if do_redo {
                    self.redo(text)
                } else {
                    self.undo(text)
                };
                UnifiedShortcutOutcome {
                    handled: true,
                    mutated,
                    write_clipboard: None,
                }
            }
            "left" => {
                self.move_line_start(text, is_shift);
                UnifiedShortcutOutcome {
                    handled: true,
                    mutated: false,
                    write_clipboard: None,
                }
            }
            "right" => {
                self.move_line_end(text, is_shift);
                UnifiedShortcutOutcome {
                    handled: true,
                    mutated: false,
                    write_clipboard: None,
                }
            }
            "up" => {
                self.move_home(text, is_shift);
                UnifiedShortcutOutcome {
                    handled: true,
                    mutated: false,
                    write_clipboard: None,
                }
            }
            "down" => {
                self.move_end(text, is_shift);
                UnifiedShortcutOutcome {
                    handled: true,
                    mutated: false,
                    write_clipboard: None,
                }
            }
            "backspace" | "u" => {
                let mutated = self.delete_to_line_start(text);
                UnifiedShortcutOutcome {
                    handled: true,
                    mutated,
                    write_clipboard: None,
                }
            }
            "delete" => {
                let mutated = self.delete_forward(text, false);
                UnifiedShortcutOutcome {
                    handled: true,
                    mutated,
                    write_clipboard: None,
                }
            }
            _ => UnifiedShortcutOutcome::default(),
        }
    }

    pub fn apply_non_char_key(
        &mut self,
        text: &mut String,
        key: &str,
        is_shift: bool,
        is_alt: bool,
        allow_vertical_nav: bool,
    ) -> UnifiedKeyOutcome {
        self.reconcile(text);
        match key {
            "backspace" => UnifiedKeyOutcome {
                handled: true,
                mutated: self.backspace(text, is_alt),
            },
            "delete" => UnifiedKeyOutcome {
                handled: true,
                mutated: self.delete_forward(text, is_alt),
            },
            "left" => {
                self.move_left(text, is_shift, is_alt);
                UnifiedKeyOutcome {
                    handled: true,
                    mutated: false,
                }
            }
            "right" => {
                self.move_right(text, is_shift, is_alt);
                UnifiedKeyOutcome {
                    handled: true,
                    mutated: false,
                }
            }
            "home" => {
                self.move_home(text, is_shift);
                UnifiedKeyOutcome {
                    handled: true,
                    mutated: false,
                }
            }
            "end" => {
                self.move_end(text, is_shift);
                UnifiedKeyOutcome {
                    handled: true,
                    mutated: false,
                }
            }
            "up" if allow_vertical_nav => {
                self.move_up(text, is_shift);
                UnifiedKeyOutcome {
                    handled: true,
                    mutated: false,
                }
            }
            "down" if allow_vertical_nav => {
                self.move_down(text, is_shift);
                UnifiedKeyOutcome {
                    handled: true,
                    mutated: false,
                }
            }
            "space" => UnifiedKeyOutcome {
                handled: true,
                mutated: self.insert_text(text, " "),
            },
            _ => UnifiedKeyOutcome::default(),
        }
    }

    pub fn utf16_selection(&self, text: &str, preedit: Option<&str>) -> UTF16Selection {
        let cur = if self.last_text == text {
            clamp_char_boundary(text, self.cursor_byte)
        } else {
            text.len()
        };
        let pre_u16 = preedit.filter(|p| !p.is_empty()).map_or(0, utf16_len);
        if pre_u16 > 0 {
            let end = utf16_len(&text[..cur]) + pre_u16;
            return UTF16Selection {
                range: end..end,
                reversed: false,
            };
        }
        if self.last_text == text {
            if let Some(r) = self.selected_range(text) {
                let s16 = utf16_len(&text[..r.start]);
                let e16 = utf16_len(&text[..r.end]);
                return UTF16Selection {
                    range: s16..e16,
                    reversed: self.is_reversed(text),
                };
            }
        }
        let pos = utf16_len(&text[..cur]);
        UTF16Selection {
            range: pos..pos,
            reversed: false,
        }
    }

    pub fn marked_utf16_range(&self, text: &str, preedit: Option<&str>) -> Option<Range<usize>> {
        let pre = preedit.filter(|p| !p.is_empty())?;
        let cur = if self.last_text == text {
            clamp_char_boundary(text, self.cursor_byte)
        } else {
            text.len()
        };
        let start = utf16_len(&text[..cur]);
        Some(start..start + utf16_len(pre))
    }

    pub fn combined_text_with_preedit(&self, text: &str, preedit: Option<&str>) -> String {
        let Some(pre) = preedit.filter(|p| !p.is_empty()) else {
            return text.to_string();
        };
        let cur = if self.last_text == text {
            clamp_char_boundary(text, self.cursor_byte)
        } else {
            text.len()
        };
        format!("{}{pre}{}", &text[..cur], &text[cur..])
    }
}

/// Strips a temporary IME marked-text span from a UTF-16 offset returned by OS IMEs.
#[inline]
pub fn strip_marked_utf16_offset(u: usize, marked_start: usize, marked_len: usize) -> usize {
    if u <= marked_start {
        u
    } else if u <= marked_start + marked_len {
        marked_start
    } else {
        u - marked_len
    }
}

/// Maps a raw UTF-8 byte offset to the corresponding display UTF-8 byte offset
/// (identity for plaintext; char-count × `'•'.len_utf8()` for masked password fields).
pub fn raw_byte_to_display_byte(raw: &str, masked: bool, raw_byte: usize) -> usize {
    let clamped = clamp_char_boundary(raw, raw_byte);
    if !masked {
        return clamped;
    }
    raw[..clamped].chars().count() * '•'.len_utf8()
}

/// Inverse of [`raw_byte_to_display_byte`]: maps a display UTF-8 byte offset back to raw UTF-8.
pub fn display_byte_to_raw_byte(raw: &str, masked: bool, display_byte: usize) -> usize {
    if !masked {
        return clamp_char_boundary(raw, display_byte);
    }
    let bullet_len = '•'.len_utf8();
    let char_idx = display_byte / bullet_len;
    raw.char_indices()
        .nth(char_idx)
        .map(|(byte_idx, _)| byte_idx)
        .unwrap_or(raw.len())
}

/// Pixel-exact character-boundary hit-testing for a single `ShapedLine`, correctly snapping
/// to the midpoint of every glyph (including the final glyph of multi-character strings).
pub fn closest_utf8_index_for_x(line: &ShapedLine, text: &str, local_x: Pixels) -> usize {
    if text.is_empty() || local_x <= px(0.0) {
        return 0;
    }
    if local_x >= line.width {
        return text.len();
    }
    let mut prev_index = 0usize;
    let mut prev_x = px(0.0);
    let mut seen_any = false;
    for run in line.runs.iter() {
        for glyph in run.glyphs.iter() {
            if glyph.position.x >= local_x {
                let chosen = if !seen_any {
                    glyph.index
                } else if glyph.position.x - local_x < local_x - prev_x {
                    glyph.index
                } else {
                    prev_index
                };
                return clamp_char_boundary(text, chosen);
            }
            prev_index = glyph.index;
            prev_x = glyph.position.x;
            seen_any = true;
        }
    }
    if seen_any {
        let chosen = if line.width - local_x < local_x - prev_x {
            text.len()
        } else {
            prev_index
        };
        clamp_char_boundary(text, chosen)
    } else {
        0
    }
}

/// Computes `(text_origin_x, next_scroll_x)` for a single-line input so the active caret
/// always remains visible during left/right navigation and horizontal drag-selection.
pub fn compute_single_line_caret_scroll(
    bounds_left: f32,
    bounds_width: f32,
    text_width: f32,
    caret_raw_x: f32,
    prev_scroll_x: f32,
    focused: bool,
    centered: bool,
) -> (f32, f32) {
    let max_vis_w = bounds_width.max(1.0);
    if text_width + 3.0 <= max_vis_w {
        if centered {
            let align_x = (max_vis_w - text_width) * 0.5;
            return (bounds_left + align_x, 0.0);
        }
        return (bounds_left, 0.0);
    }
    if !focused {
        return (bounds_left, 0.0);
    }
    let max_scroll = (text_width + 3.0 - max_vis_w).max(0.0);
    let mut scroll_x = prev_scroll_x.clamp(0.0, max_scroll);
    if caret_raw_x < scroll_x {
        scroll_x = caret_raw_x.clamp(0.0, max_scroll);
    } else if caret_raw_x + 3.0 > scroll_x + max_vis_w {
        scroll_x = (caret_raw_x + 3.0 - max_vis_w).clamp(0.0, max_scroll);
    }
    (bounds_left - scroll_x, scroll_x)
}

/// Per-GPUI `App` registry storing unified editing & selection state keyed by [`ImeAnchorKey`].
/// Stored as a GPUI `Global` so every `App` instance (including parallel headless tests) is
/// strictly isolated with zero cross-test interference.
#[derive(Default)]
pub struct UnifiedTextInputRegistry {
    entries: HashMap<ImeAnchorKey, UnifiedTextEditState>,
    active_drag_key: Option<ImeAnchorKey>,
    mouse_down_seq: u64,
}

impl Global for UnifiedTextInputRegistry {}

pub fn unified_input_snapshot(
    cx: &App,
    key: ImeAnchorKey,
    text: &str,
    legacy_selected_all: bool,
) -> UnifiedInputSnapshot {
    if let Some(reg) = cx.try_global::<UnifiedTextInputRegistry>() {
        if let Some(st) = reg.entries.get(&key) {
            if st.last_text == text {
                let sel = st.selected_range(text).or_else(|| {
                    (legacy_selected_all && !text.is_empty()).then_some(0..text.len())
                });
                let cur = clamp_char_boundary(text, st.cursor_byte);
                return UnifiedInputSnapshot {
                    cursor_byte: cur,
                    selected_range: sel,
                    scroll_x: st.scroll_x,
                    is_dragging: st.is_dragging,
                    caret_moved_since_scroll: st.last_scroll_caret != Some((cur, text.len())),
                };
            }
        }
    }
    UnifiedInputSnapshot {
        cursor_byte: text.len(),
        selected_range: (legacy_selected_all && !text.is_empty()).then_some(0..text.len()),
        scroll_x: 0.0,
        is_dragging: false,
        caret_moved_since_scroll: true,
    }
}

pub fn unified_input_with_mut<R>(
    cx: &mut App,
    key: ImeAnchorKey,
    text: &str,
    f: impl FnOnce(&mut UnifiedTextEditState) -> R,
) -> R {
    let reg = cx.default_global::<UnifiedTextInputRegistry>();
    let entry = reg.entries.entry(key).or_default();
    entry.reconcile(text);
    f(entry)
}

/// Reconciles the unified edit state for `key` against `text` and runs `f(state, text)`
/// without overlapping immutable/mutable borrows on the caller's `String` buffer.
pub fn unified_input_edit<R>(
    cx: &mut App,
    key: ImeAnchorKey,
    text: &mut String,
    f: impl FnOnce(&mut UnifiedTextEditState, &mut String) -> R,
) -> R {
    let reg = cx.default_global::<UnifiedTextInputRegistry>();
    let entry = reg.entries.entry(key).or_default();
    entry.reconcile(text.as_str());
    f(entry, text)
}

pub fn unified_input_update_scroll_x(
    cx: &mut App,
    key: ImeAnchorKey,
    text: &str,
    scroll_x: f32,
) {
    let reg = cx.default_global::<UnifiedTextInputRegistry>();
    let entry = reg.entries.entry(key).or_default();
    if entry.last_text != text {
        entry.reconcile(text);
    }
    entry.scroll_x = scroll_x;
    entry.last_scroll_caret = Some((clamp_char_boundary(text, entry.cursor_byte), text.len()));
}

pub fn unified_input_wheel_scroll_x(
    cx: &mut App,
    key: ImeAnchorKey,
    text: &str,
    delta_x: f32,
    max_scroll: f32,
) -> bool {
    if max_scroll <= 0.0 || !delta_x.is_finite() || delta_x.abs() < 0.1 {
        return false;
    }
    let reg = cx.default_global::<UnifiedTextInputRegistry>();
    let entry = reg.entries.entry(key).or_default();
    if entry.last_text != text {
        entry.reconcile(text);
    }
    let next = (entry.scroll_x + delta_x).clamp(0.0, max_scroll);
    let changed = (next - entry.scroll_x).abs() > 0.25;
    entry.scroll_x = next;
    entry.last_scroll_caret = Some((clamp_char_boundary(text, entry.cursor_byte), text.len()));
    changed
}

pub fn unified_input_select_all(cx: &mut App, key: ImeAnchorKey, text: &str) -> bool {
    unified_input_with_mut(cx, key, text, |st| st.select_all(text))
}

pub fn unified_input_begin_mouse_selection(
    cx: &mut App,
    key: ImeAnchorKey,
    text: &str,
    byte_idx: usize,
    click_count: usize,
    shift: bool,
    multiline: bool,
) {
    let reg = cx.default_global::<UnifiedTextInputRegistry>();
    reg.mouse_down_seq = reg.mouse_down_seq.wrapping_add(1);
    let seq = reg.mouse_down_seq;
    // Clear any stale drag state on other anchor keys.
    if let Some(prev_key) = reg.active_drag_key.take() {
        if prev_key != key {
            if let Some(prev) = reg.entries.get_mut(&prev_key) {
                prev.finish_mouse_selection();
            }
        }
    }
    let entry = reg.entries.entry(key).or_default();
    entry.begin_mouse_selection(text, byte_idx, click_count, shift, multiline);
    entry.click_origin_seq = seq;
    reg.active_drag_key = Some(key);
}

pub fn unified_input_update_mouse_selection(
    cx: &mut App,
    key: ImeAnchorKey,
    text: &str,
    byte_idx: usize,
    multiline: bool,
) -> bool {
    let reg = cx.default_global::<UnifiedTextInputRegistry>();
    if reg.active_drag_key != Some(key) {
        return false;
    }
    let Some(entry) = reg.entries.get_mut(&key) else {
        return false;
    };
    entry.update_mouse_selection(text, byte_idx, multiline)
}

pub fn unified_input_finish_mouse_selection(cx: &mut App, key: ImeAnchorKey) -> bool {
    let reg = cx.default_global::<UnifiedTextInputRegistry>();
    if reg.active_drag_key == Some(key) {
        reg.active_drag_key = None;
    }
    reg.entries
        .get_mut(&key)
        .is_some_and(UnifiedTextEditState::finish_mouse_selection)
}

pub fn unified_input_is_dragging(cx: &App, key: ImeAnchorKey, text: &str) -> bool {
    cx.try_global::<UnifiedTextInputRegistry>()
        .is_some_and(|reg| {
            reg.active_drag_key == Some(key)
                && reg
                    .entries
                    .get(&key)
                    .is_some_and(|st| st.is_dragging && st.last_text == text)
        })
}

/// Resets selection/cursor for `key` on keyboard focus transitions while preserving a
/// selection that was just initiated by a pointer `MouseDown` on the same tick.
pub fn unified_input_reset_on_focus_change(cx: &mut App, key: ImeAnchorKey) {
    let Some(reg) = cx.try_global::<UnifiedTextInputRegistry>() else {
        return;
    };
    let active_click_drag = reg.active_drag_key == Some(key)
        && reg.entries.get(&key).is_some_and(|st| st.is_dragging);
    if active_click_drag {
        return;
    }
    let reg = cx.default_global::<UnifiedTextInputRegistry>();
    reg.entries.remove(&key);
}

/// Unconditionally clears selection/undo/cursor state for `key` (e.g. on blur or field clear).
pub fn unified_input_force_reset(cx: &mut App, key: ImeAnchorKey) {
    if cx.try_global::<UnifiedTextInputRegistry>().is_none() {
        return;
    }
    let reg = cx.default_global::<UnifiedTextInputRegistry>();
    if reg.active_drag_key == Some(key) {
        reg.active_drag_key = None;
    }
    reg.entries.remove(&key);
}

pub fn unified_input_selected_text(cx: &App, key: ImeAnchorKey, text: &str) -> Option<String> {
    let snap = unified_input_snapshot(cx, key, text, false);
    snap.selected_range
        .and_then(|r| text.get(r))
        .map(str::to_string)
}

pub fn unified_input_utf16_selection(
    cx: &App,
    key: ImeAnchorKey,
    text: &str,
    preedit: Option<&str>,
) -> UTF16Selection {
    if let Some(reg) = cx.try_global::<UnifiedTextInputRegistry>() {
        if let Some(st) = reg.entries.get(&key) {
            return st.utf16_selection(text, preedit);
        }
    }
    let total = utf16_len(text) + preedit.filter(|p| !p.is_empty()).map_or(0, utf16_len);
    UTF16Selection {
        range: total..total,
        reversed: false,
    }
}

pub fn unified_input_marked_utf16_range(
    cx: &App,
    key: ImeAnchorKey,
    text: &str,
    preedit: Option<&str>,
) -> Option<Range<usize>> {
    if let Some(reg) = cx.try_global::<UnifiedTextInputRegistry>() {
        if let Some(st) = reg.entries.get(&key) {
            return st.marked_utf16_range(text, preedit);
        }
    }
    let pre = preedit.filter(|p| !p.is_empty())?;
    let start = utf16_len(text);
    Some(start..start + utf16_len(pre))
}

pub fn unified_input_combined_text(
    cx: &App,
    key: ImeAnchorKey,
    text: &str,
    preedit: Option<&str>,
) -> String {
    if let Some(reg) = cx.try_global::<UnifiedTextInputRegistry>() {
        if let Some(st) = reg.entries.get(&key) {
            return st.combined_text_with_preedit(text, preedit);
        }
    }
    match preedit.filter(|p| !p.is_empty()) {
        Some(p) => format!("{text}{p}"),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_all_partial_drag_copy_cut_paste_replace_and_undo_work_with_cjk() {
        let mut buf = "1 (node #50)> 你好世界 <@e2>".to_string();
        let mut st = UnifiedTextEditState::new();

        // 1. Cmd+A selects entire text without deleting
        let out = st.apply_shortcut(&mut buf, "a", false, false, false, None);
        assert!(out.handled && !out.mutated);
        assert_eq!(st.selected_text(&buf), Some(buf.as_str()));

        // 2. Cmd+C copies selected text
        let copy = st.apply_shortcut(&mut buf, "c", false, false, false, None);
        assert!(copy.handled && !copy.mutated);
        assert_eq!(copy.write_clipboard.as_deref(), Some(buf.as_str()));

        // 3. Mouse drag selects exact substring ("你好世界")
        let s = buf.find("你好").unwrap();
        let e = s + "你好世界".len();
        st.begin_mouse_selection(&buf, s, 1, false, false);
        assert!(st.update_mouse_selection(&buf, e, false));
        assert!(st.finish_mouse_selection());
        assert_eq!(st.selected_text(&buf), Some("你好世界"));

        // 4. Typing replaces ONLY the dragged selection
        assert!(st.insert_text(&mut buf, "Fabushi"));
        assert_eq!(buf, "1 (node #50)> Fabushi <@e2>");
        assert_eq!(st.selected_range(&buf), None);

        // 5. Undo restores original text cleanly
        let undo = st.apply_shortcut(&mut buf, "z", false, false, false, None);
        assert!(undo.handled && undo.mutated);
        assert_eq!(buf, "1 (node #50)> 你好世界 <@e2>");

        // 6. Redo re-applies replacement
        let redo = st.apply_shortcut(&mut buf, "z", true, false, false, None);
        assert!(redo.handled && redo.mutated);
        assert_eq!(buf, "1 (node #50)> Fabushi <@e2>");

        // 7. Double-click selects word and Cmd+X cuts it
        let word_pos = buf.find("Fabushi").unwrap() + 2;
        st.begin_mouse_selection(&buf, word_pos, 2, false, false);
        st.finish_mouse_selection();
        assert_eq!(st.selected_text(&buf), Some("Fabushi"));
        let cut = st.apply_shortcut(&mut buf, "x", false, false, false, None);
        assert!(cut.handled && cut.mutated);
        assert_eq!(cut.write_clipboard.as_deref(), Some("Fabushi"));
        assert_eq!(buf, "1 (node #50)>  <@e2>");

        // 8. Triple-click selects entire single-line buffer, Backspace clears it
        st.begin_mouse_selection(&buf, 2, 3, false, false);
        st.finish_mouse_selection();
        assert_eq!(st.selected_text(&buf), Some("1 (node #50)>  <@e2>"));
        let bs = st.apply_non_char_key(&mut buf, "backspace", false, false, false);
        assert!(bs.handled && bs.mutated);
        assert_eq!(buf, "");
    }

    #[test]
    fn masked_field_blocks_copy_and_cut_and_maps_utf8_offsets() {
        let mut secret = "p@ss你好!".to_string();
        let mut st = UnifiedTextEditState::new();
        st.select_all(&secret);

        let copy = st.apply_shortcut(&mut secret, "c", false, true, false, None);
        assert!(copy.handled);
        assert_eq!(copy.write_clipboard, None);
        let cut = st.apply_shortcut(&mut secret, "x", false, true, false, None);
        assert!(cut.handled && !cut.mutated);
        assert_eq!(cut.write_clipboard, None);
        assert_eq!(secret, "p@ss你好!");

        // Byte mapping for masked bullets
        let raw_idx = "p@ss你".len();
        let disp_idx = raw_byte_to_display_byte(&secret, true, raw_idx);
        assert_eq!(disp_idx, 5 * '•'.len_utf8());
        assert_eq!(display_byte_to_raw_byte(&secret, true, disp_idx), raw_idx);
    }

    #[test]
    fn caret_horizontal_scroll_tracks_caret_in_overflowing_single_line() {
        // Long text (500px) in narrow 200px pill, caret at end -> tail-scrolls to 303px
        let (origin_end, scroll_end) =
            compute_single_line_caret_scroll(40.0, 200.0, 500.0, 500.0, 0.0, true, false);
        assert!((scroll_end - 303.0).abs() < 0.01);
        assert!((origin_end - (40.0 - 303.0)).abs() < 0.01);

        // Moving caret back to 100px scrolls left smoothly to reveal caret at 100px
        let (origin_mid, scroll_mid) =
            compute_single_line_caret_scroll(40.0, 200.0, 500.0, 100.0, scroll_end, true, false);
        assert!((scroll_mid - 100.0).abs() < 0.01);
        assert!((origin_mid - (40.0 - 100.0)).abs() < 0.01);

        // Moving caret to 150px stays inside visible [100, 300] without unnecessary jump
        let (_, scroll_stable) =
            compute_single_line_caret_scroll(40.0, 200.0, 500.0, 150.0, scroll_mid, true, false);
        assert!((scroll_stable - 100.0).abs() < 0.01);
    }

    #[test]
    fn ime_range_replacement_and_external_reconcile_work_cleanly() {
        let mut buf = "你好世界".to_string();
        let mut st = UnifiedTextEditState::new();
        st.select_all(&buf);
        // Empty-string IME replace (macOS Backspace with active selection) deletes selection
        assert!(st.apply_ime_replace(&mut buf, Some(0..4), "", None, false));
        assert_eq!(buf, "");

        // External replacement auto-reconciles cursor to end and drops stale selection
        buf = "external text".to_string();
        st.reconcile(&buf);
        assert_eq!(st.cursor_byte, buf.len());
        assert_eq!(st.selected_range(&buf), None);
    }
}
