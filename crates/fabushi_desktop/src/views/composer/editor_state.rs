//! Keyboard Editing, Selection, Undo/Redo, Formatting Wrap & Trigger Detection (`editor_state`).

use std::path::PathBuf;
use super::ime_machine::ImeSafetyMachine;

#[derive(Debug, Clone)]
pub struct ComposerEditorState {
    pub selection_anchor: Option<usize>,
    pub undo_stack: Vec<(String, usize)>,
    pub redo_stack: Vec<(String, usize)>,
    pub attachments: Vec<PathBuf>,
    pub send_options_open: bool,
    pub send_silent: bool,
    pub scheduled_at_secs: Option<i64>,
    pub selector_search_focused: bool,
}

impl Default for ComposerEditorState {
    fn default() -> Self {
        Self::new()
    }
}

impl ComposerEditorState {
    pub fn new() -> Self {
        Self {
            selection_anchor: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            attachments: Vec::new(),
            send_options_open: false,
            send_silent: false,
            scheduled_at_secs: None,
            selector_search_focused: false,
        }
    }

    pub fn push_undo(&mut self, ime: &ImeSafetyMachine) {
        let snap = (ime.text_buffer.clone(), ime.cursor_index);
        if self.undo_stack.last() != Some(&snap) {
            self.undo_stack.push(snap);
            if self.undo_stack.len() > 100 {
                self.undo_stack.remove(0);
            }
            self.redo_stack.clear();
        }
    }

    pub fn undo(&mut self, ime: &mut ImeSafetyMachine) -> bool {
        if let Some((buf, cur)) = self.undo_stack.pop() {
            self.redo_stack.push((ime.text_buffer.clone(), ime.cursor_index));
            ime.text_buffer = buf;
            ime.cursor_index = clamp_char_boundary(&ime.text_buffer, cur);
            self.selection_anchor = None;
            return true;
        }
        false
    }

    pub fn redo(&mut self, ime: &mut ImeSafetyMachine) -> bool {
        if let Some((buf, cur)) = self.redo_stack.pop() {
            self.undo_stack.push((ime.text_buffer.clone(), ime.cursor_index));
            ime.text_buffer = buf;
            ime.cursor_index = clamp_char_boundary(&ime.text_buffer, cur);
            self.selection_anchor = None;
            return true;
        }
        false
    }

    pub fn selected_range(&self, cursor: usize) -> Option<(usize, usize)> {
        self.selection_anchor.and_then(|anc| {
            if anc == cursor {
                None
            } else {
                Some((anc.min(cursor), anc.max(cursor)))
            }
        })
    }

    pub fn clamped_selected_range(&self, text: &str, cursor: usize) -> Option<(usize, usize)> {
        let cur = clamp_char_boundary(text, cursor);
        self.selection_anchor.and_then(|raw_anc| {
            let anc = clamp_char_boundary(text, raw_anc);
            if anc == cur {
                None
            } else {
                Some((anc.min(cur), anc.max(cur)))
            }
        })
    }

    pub fn selected_text<'a>(&self, ime: &'a ImeSafetyMachine) -> Option<&'a str> {
        self.clamped_selected_range(&ime.text_buffer, ime.cursor_index)
            .and_then(|(s, e)| ime.text_buffer.get(s..e))
    }

    pub fn select_all(&mut self, ime: &mut ImeSafetyMachine) {
        if ime.text_buffer.is_empty() {
            self.selection_anchor = None;
            ime.cursor_index = 0;
        } else {
            self.selection_anchor = Some(0);
            ime.cursor_index = ime.text_buffer.len();
        }
    }

    pub fn move_left(&mut self, ime: &mut ImeSafetyMachine, extend_selection: bool, by_word: bool) {
        let cur = clamp_char_boundary(&ime.text_buffer, ime.cursor_index);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            if let Some((s, _)) = self.clamped_selected_range(&ime.text_buffer, cur) {
                ime.cursor_index = s;
                self.selection_anchor = None;
                return;
            }
            self.selection_anchor = None;
        }
        ime.cursor_index = if by_word {
            prev_word_boundary(&ime.text_buffer, cur)
        } else {
            prev_char_boundary(&ime.text_buffer, cur)
        };
    }

    pub fn move_right(&mut self, ime: &mut ImeSafetyMachine, extend_selection: bool, by_word: bool) {
        let cur = clamp_char_boundary(&ime.text_buffer, ime.cursor_index);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            if let Some((_, e)) = self.clamped_selected_range(&ime.text_buffer, cur) {
                ime.cursor_index = e;
                self.selection_anchor = None;
                return;
            }
            self.selection_anchor = None;
        }
        ime.cursor_index = if by_word {
            next_word_boundary(&ime.text_buffer, cur)
        } else {
            next_char_boundary(&ime.text_buffer, cur)
        };
    }

    pub fn move_home(&mut self, ime: &mut ImeSafetyMachine, extend_selection: bool) {
        let cur = clamp_char_boundary(&ime.text_buffer, ime.cursor_index);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            self.selection_anchor = None;
        }
        ime.cursor_index = 0;
    }

    pub fn move_end(&mut self, ime: &mut ImeSafetyMachine, extend_selection: bool) {
        let cur = clamp_char_boundary(&ime.text_buffer, ime.cursor_index);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            self.selection_anchor = None;
        }
        ime.cursor_index = ime.text_buffer.len();
    }

    pub fn move_line_start(&mut self, ime: &mut ImeSafetyMachine, extend_selection: bool) {
        let cur = clamp_char_boundary(&ime.text_buffer, ime.cursor_index);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            self.selection_anchor = None;
        }
        let line_start = ime.text_buffer[..cur]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        ime.cursor_index = line_start;
    }

    pub fn move_line_end(&mut self, ime: &mut ImeSafetyMachine, extend_selection: bool) {
        let cur = clamp_char_boundary(&ime.text_buffer, ime.cursor_index);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            self.selection_anchor = None;
        }
        let line_end = ime.text_buffer[cur..]
            .find('\n')
            .map(|off| cur + off)
            .unwrap_or(ime.text_buffer.len());
        ime.cursor_index = line_end;
    }

    pub fn move_up(&mut self, ime: &mut ImeSafetyMachine, extend_selection: bool) {
        let text = &ime.text_buffer;
        let cur = clamp_char_boundary(text, ime.cursor_index);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            self.selection_anchor = None;
        }
        let line_start = text[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0);
        if line_start == 0 {
            ime.cursor_index = 0;
            return;
        }
        let col_chars = text[line_start..cur].chars().count();
        let prev_line_end = line_start - 1;
        let prev_line_start = text[..prev_line_end].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let prev_line = &text[prev_line_start..prev_line_end];
        let byte_off = prev_line
            .char_indices()
            .nth(col_chars)
            .map(|(i, _)| i)
            .unwrap_or(prev_line.len());
        ime.cursor_index = prev_line_start + byte_off;
    }

    pub fn move_down(&mut self, ime: &mut ImeSafetyMachine, extend_selection: bool) {
        let text = &ime.text_buffer;
        let cur = clamp_char_boundary(text, ime.cursor_index);
        if extend_selection && self.selection_anchor.is_none() {
            self.selection_anchor = Some(cur);
        } else if !extend_selection {
            self.selection_anchor = None;
        }
        let line_start = text[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let col_chars = text[line_start..cur].chars().count();
        let Some(rel_nl) = text[cur..].find('\n') else {
            ime.cursor_index = text.len();
            return;
        };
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
        ime.cursor_index = next_line_start + byte_off;
    }

    pub fn set_cursor_byte(&mut self, ime: &mut ImeSafetyMachine, byte_idx: usize, extend_selection: bool) {
        let cur = clamp_char_boundary(&ime.text_buffer, ime.cursor_index);
        let target = clamp_char_boundary(&ime.text_buffer, byte_idx);
        if extend_selection {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(cur);
            }
        } else {
            self.selection_anchor = None;
        }
        ime.cursor_index = target;
    }

    pub fn set_selection_range(&mut self, ime: &mut ImeSafetyMachine, anchor: usize, head: usize) {
        let a = clamp_char_boundary(&ime.text_buffer, anchor);
        let h = clamp_char_boundary(&ime.text_buffer, head);
        if a == h {
            self.selection_anchor = None;
        } else {
            self.selection_anchor = Some(a);
        }
        ime.cursor_index = h;
    }

    pub fn select_word_at(&mut self, ime: &mut ImeSafetyMachine, byte_idx: usize) -> std::ops::Range<usize> {
        let range = crate::views::stage::selectable_text::word_range_at(&ime.text_buffer, byte_idx);
        self.set_selection_range(ime, range.start, range.end);
        range
    }

    pub fn select_line_at(&mut self, ime: &mut ImeSafetyMachine, byte_idx: usize) -> std::ops::Range<usize> {
        let range = line_range_at(&ime.text_buffer, byte_idx);
        self.set_selection_range(ime, range.start, range.end);
        range
    }

    pub fn insert_at_cursor(&mut self, ime: &mut ImeSafetyMachine, text: &str) {
        self.push_undo(ime);
        let cur = clamp_char_boundary(&ime.text_buffer, ime.cursor_index);
        if let Some((s, e)) = self.clamped_selected_range(&ime.text_buffer, cur) {
            ime.text_buffer.replace_range(s..e, text);
            ime.cursor_index = s + text.len();
            self.selection_anchor = None;
        } else {
            ime.text_buffer.insert_str(cur, text);
            ime.cursor_index = cur + text.len();
        }
        ime.reset_commit_fence();
    }

    pub fn replace_utf8_range(
        &mut self,
        ime: &mut ImeSafetyMachine,
        start: usize,
        end: usize,
        text: &str,
    ) -> bool {
        let s = clamp_char_boundary(&ime.text_buffer, start);
        let e = clamp_char_boundary(&ime.text_buffer, end).max(s);
        if s == e && text.is_empty() {
            return false;
        }
        self.push_undo(ime);
        ime.text_buffer.replace_range(s..e, text);
        ime.cursor_index = s + text.len();
        self.selection_anchor = None;
        ime.reset_commit_fence();
        true
    }

    pub fn backspace_or_delete_sel(&mut self, ime: &mut ImeSafetyMachine) {
        let cur = clamp_char_boundary(&ime.text_buffer, ime.cursor_index);
        if let Some((s, e)) = self.clamped_selected_range(&ime.text_buffer, cur) {
            self.push_undo(ime);
            ime.text_buffer.replace_range(s..e, "");
            ime.cursor_index = s;
            self.selection_anchor = None;
        } else if let Some((s, e)) = atomic_reference_chip_span_before_cursor(&ime.text_buffer, cur) {
            self.push_undo(ime);
            ime.text_buffer.replace_range(s..e, "");
            ime.cursor_index = s;
        } else if cur > 0 {
            self.push_undo(ime);
            let prev = prev_char_boundary(&ime.text_buffer, cur);
            ime.text_buffer.replace_range(prev..cur, "");
            ime.cursor_index = prev;
        }
    }

    pub fn delete_prev_word(&mut self, ime: &mut ImeSafetyMachine) {
        let cur = clamp_char_boundary(&ime.text_buffer, ime.cursor_index);
        if self.clamped_selected_range(&ime.text_buffer, cur).is_some() {
            self.backspace_or_delete_sel(ime);
            return;
        }
        if cur == 0 {
            return;
        }
        self.push_undo(ime);
        if let Some((s, e)) = atomic_reference_chip_span_before_cursor(&ime.text_buffer, cur) {
            ime.text_buffer.replace_range(s..e, "");
            ime.cursor_index = s;
            return;
        }
        let prev = prev_word_boundary(&ime.text_buffer, cur);
        ime.text_buffer.replace_range(prev..cur, "");
        ime.cursor_index = prev;
    }

    pub fn delete_to_line_start(&mut self, ime: &mut ImeSafetyMachine) {
        let cur = clamp_char_boundary(&ime.text_buffer, ime.cursor_index);
        if self.clamped_selected_range(&ime.text_buffer, cur).is_some() {
            self.backspace_or_delete_sel(ime);
            return;
        }
        if cur == 0 {
            return;
        }
        let line_start = ime.text_buffer[..cur]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let delete_from = if line_start == cur {
            prev_char_boundary(&ime.text_buffer, cur)
        } else {
            line_start
        };
        if delete_from < cur {
            self.push_undo(ime);
            ime.text_buffer.replace_range(delete_from..cur, "");
            ime.cursor_index = delete_from;
            self.selection_anchor = None;
        }
    }

    pub fn delete_forward(&mut self, ime: &mut ImeSafetyMachine) {
        let cur = clamp_char_boundary(&ime.text_buffer, ime.cursor_index);
        if let Some((s, e)) = self.clamped_selected_range(&ime.text_buffer, cur) {
            self.push_undo(ime);
            ime.text_buffer.replace_range(s..e, "");
            ime.cursor_index = s;
            self.selection_anchor = None;
        } else if cur < ime.text_buffer.len() {
            self.push_undo(ime);
            let next = next_char_boundary(&ime.text_buffer, cur);
            ime.text_buffer.replace_range(cur..next, "");
        }
    }

    pub fn delete_next_word(&mut self, ime: &mut ImeSafetyMachine) {
        let cur = clamp_char_boundary(&ime.text_buffer, ime.cursor_index);
        if self.clamped_selected_range(&ime.text_buffer, cur).is_some() {
            self.delete_forward(ime);
            return;
        }
        if cur >= ime.text_buffer.len() {
            return;
        }
        self.push_undo(ime);
        let next = next_word_boundary(&ime.text_buffer, cur);
        ime.text_buffer.replace_range(cur..next, "");
    }

    pub fn wrap_selection(&mut self, ime: &mut ImeSafetyMachine, prefix: &str, suffix: &str) {
        self.push_undo(ime);
        let cur = clamp_char_boundary(&ime.text_buffer, ime.cursor_index);
        if let Some((s, e)) = self.clamped_selected_range(&ime.text_buffer, cur) {
            let inner = ime.text_buffer[s..e].to_string();
            let wrapped = format!("{}{}{}", prefix, inner, suffix);
            ime.text_buffer.replace_range(s..e, &wrapped);
            self.selection_anchor = Some(s + prefix.len());
            ime.cursor_index = s + prefix.len() + inner.len();
        } else {
            let marker = format!("{}{}", prefix, suffix);
            ime.text_buffer.insert_str(cur, &marker);
            ime.cursor_index = cur + prefix.len();
        }
    }
}

pub fn clamp_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

pub fn line_range_at(text: &str, byte_idx: usize) -> std::ops::Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let pos = clamp_char_boundary(text, byte_idx);
    let line_start = text[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = text[pos..]
        .find('\n')
        .map(|off| pos + off)
        .unwrap_or(text.len());
    line_start..line_end
}

pub fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let idx = clamp_char_boundary(s, idx);
    if idx == 0 {
        return 0;
    }
    let mut p = idx - 1;
    while p > 0 && !s.is_char_boundary(p) {
        p -= 1;
    }
    p
}

pub fn next_char_boundary(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let mut n = idx + 1;
    while n < s.len() && !s.is_char_boundary(n) {
        n += 1;
    }
    n
}

fn prev_word_boundary(s: &str, idx: usize) -> usize {
    let mut i = prev_char_boundary(s, idx);
    while i > 0 && s[..i].chars().next_back().is_some_and(|c| c.is_whitespace()) {
        i = prev_char_boundary(s, i);
    }
    while i > 0 && s[..i].chars().next_back().is_some_and(|c| !c.is_whitespace()) {
        i = prev_char_boundary(s, i);
    }
    i
}

fn next_word_boundary(s: &str, idx: usize) -> usize {
    let mut i = next_char_boundary(s, idx);
    while i < s.len() && s[i..].chars().next().is_some_and(|c| c.is_whitespace()) {
        i = next_char_boundary(s, i);
    }
    while i < s.len() && s[i..].chars().next().is_some_and(|c| !c.is_whitespace()) {
        i = next_char_boundary(s, i);
    }
    i
}

/// Detects active `@mention`, `/command`, `$skill`, `#hashtag`, or `:emoji:` token immediately before cursor.
pub fn detect_autocomplete_trigger(text: &str, cursor: usize) -> Option<(char, String, usize)> {
    let cur = clamp_char_boundary(text, cursor);
    let prefix = &text[..cur];
    let token_start = prefix
        .char_indices()
        .rev()
        .find(|&(_, ch)| ch.is_whitespace())
        .map(|(i, ch)| i + ch.len_utf8())
        .unwrap_or(0);
    let token = &prefix[token_start..];
    let first = token.chars().next()?;
    if first == '$' {
        let rest = &token[1..];
        if !rest.is_empty()
            && rest
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '$'))
        {
            return None;
        }
        return Some((first, token.to_string(), token_start));
    }
    if matches!(first, '@' | '/' | '#' | ':') && !token[first.len_utf8()..].contains(':') {
        Some((first, token.to_string(), token_start))
    } else {
        None
    }
}

/// Parses a live inline-bot prefix `@<bot_username> <query>` at the start of the composer.
///
/// Explicitly rejects OpenBot structured reference chips (`@[Label](kind:id)`), context prefixes
/// (`@file:`, `@dir:`, `@url:`, `@diff`), and group broadcast mentions (`@everyone`, `@all`, `@here`).
pub fn parse_inline_bot_query_prefix(text: &str) -> Option<(String, String)> {
    let rest = text.strip_prefix('@')?;
    if rest.starts_with('[') {
        return None;
    }
    let space_idx = rest.find(' ')?;
    let uname = &rest[..space_idx];
    if uname.len() < 3 || uname.len() > 32 {
        return None;
    }
    if !uname
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    if uname.as_bytes()[0].is_ascii_digit() {
        return None;
    }
    let lower = uname.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "file" | "dir" | "url" | "diff" | "everyone" | "all" | "here" | "channel"
    ) {
        return None;
    }
    let query = rest[space_idx + 1..].to_string();
    Some((uname.to_string(), query))
}

/// If the cursor sits immediately after a completed OpenBot structured reference chip
/// (`@[Display Name](kind:id)`, `@everyone`, or `$skill:<slug>` / `$mcp:<slug>` / `$workflow:<slug>` /
/// `$routine:<slug>`, optionally followed by a single trailing space), returns `(start_byte, end_byte)`
/// on valid UTF-8 boundaries so Backspace deletes the chip atomically.
pub fn atomic_reference_chip_span_before_cursor(text: &str, cursor: usize) -> Option<(usize, usize)> {
    let cur = clamp_char_boundary(text, cursor);
    if cur == 0 {
        return None;
    }
    let prefix = &text[..cur];
    let trimmed = prefix.strip_suffix(' ').unwrap_or(prefix);
    if trimmed.is_empty() {
        return None;
    }

    // 1. Structured `@[Display Name](kind:id)` reference chip.
    if trimmed.ends_with(')') {
        let chip_end = trimmed.len();
        let before_close = &text[..chip_end - 1];
        if let Some(lp_idx) = before_close.rfind("](") {
            let target = &before_close[lp_idx + 2..];
            if !target.is_empty()
                && !target.contains(')')
                && !target.contains('\n')
                && target.contains(':')
            {
                let before_br = &text[..lp_idx];
                if let Some(start_idx) = before_br.rfind("@[") {
                    let label = &before_br[start_idx + 2..];
                    if !label.is_empty() && !label.contains(']') && !label.contains('\n') {
                        return Some((start_idx, cur));
                    }
                }
            }
        }
    }

    // 2. Word-bounded `@everyone` and `$skill:<slug>` / `$mcp:<slug>` / `$workflow:<slug>` / `$routine:<slug>` chips.
    let token_start = trimmed
        .rfind(|c: char| c.is_whitespace())
        .map(|idx| idx + trimmed[idx..].chars().next().map_or(1, char::len_utf8))
        .unwrap_or(0);
    let token = &trimmed[token_start..];
    if token.eq_ignore_ascii_case("@everyone") {
        return Some((token_start, cur));
    }
    if let Some(rest) = token.strip_prefix('$') {
        if let Some((kind, slug)) = rest.split_once(':') {
            let valid_kind = matches!(
                kind.to_ascii_lowercase().as_str(),
                "skill" | "mcp" | "workflow" | "routine"
            );
            if valid_kind
                && !slug.is_empty()
                && slug
                    .chars()
                    .all(|c| !c.is_whitespace() && !matches!(c, '$' | '@' | '\n' | '\r'))
            {
                return Some((token_start, cur));
            }
        }
    }
    None
}

#[cfg(test)]
mod atomic_chip_tests {
    use super::*;

    #[std::prelude::v1::test]
    fn backspace_deletes_openbot_reference_chip_atomically_including_cjk() {
        let mut ime = ImeSafetyMachine::with_text("请让 @[小红书助手](agent:bot_1) 处理");
        ime.cursor_index = "请让 @[小红书助手](agent:bot_1) ".len();
        let mut ed = ComposerEditorState::new();
        ed.backspace_or_delete_sel(&mut ime);
        assert_eq!(ime.text(), "请让 处理");
        assert_eq!(ime.cursor_index, "请让 ".len());
    }

    #[std::prelude::v1::test]
    fn backspace_on_normal_text_removes_single_char() {
        let mut ime = ImeSafetyMachine::with_text("hello (world)");
        let mut ed = ComposerEditorState::new();
        ed.backspace_or_delete_sel(&mut ime);
        assert_eq!(ime.text(), "hello (world");
    }

    #[std::prelude::v1::test]
    fn selection_and_prev_char_boundary_guard_stale_oob_and_mid_utf8_offsets() {
        assert_eq!(prev_char_boundary("你好", 999), 3);
        assert_eq!(prev_char_boundary("你好", 6), 3);
        assert_eq!(prev_char_boundary("你好", 3), 0);
        assert_eq!(prev_char_boundary("", 99), 0);

        let mut ime = ImeSafetyMachine::with_text("你好世界");
        let mut ed = ComposerEditorState::new();
        // Mid-UTF-8 anchor + OOB cursor must not panic across any editor mutation
        ed.selection_anchor = Some(2);
        ime.cursor_index = 999;
        assert_eq!(ed.selected_text(&ime), Some("你好世界"));

        ed.wrap_selection(&mut ime, "**", "**");
        assert_eq!(ime.text(), "**你好世界**");

        ed.selection_anchor = Some(999);
        ime.cursor_index = 4; // inside '你'
        ed.insert_at_cursor(&mut ime, "!");
        assert!(ime.text().ends_with('!'));

        ed.selection_anchor = Some(999);
        ime.cursor_index = 1;
        ed.backspace_or_delete_sel(&mut ime);
        assert_eq!(ime.text(), "*");

        ed.selection_anchor = Some(50);
        ime.cursor_index = 0;
        ed.delete_forward(&mut ime);
        assert_eq!(ime.text(), "");
    }

    #[std::prelude::v1::test]
    fn line_word_selection_and_line_editing_work_with_cjk_and_multiline() {
        let mut ime = ImeSafetyMachine::with_text("但是到底是对是错");
        let mut ed = ComposerEditorState::new();

        // Select all keeps text intact and spans full buffer
        ed.select_all(&mut ime);
        assert_eq!(ime.text(), "但是到底是对是错");
        assert_eq!(ed.selected_text(&ime), Some("但是到底是对是错"));

        // Partial selection via set_selection_range & replacement
        let start = "但是".len();
        let end = "但是到底".len();
        ed.set_selection_range(&mut ime, start, end);
        assert_eq!(ed.selected_text(&ime), Some("到底"));
        ed.insert_at_cursor(&mut ime, "究竟");
        assert_eq!(ime.text(), "但是究竟是对是错");
        assert!(ed.undo(&mut ime));
        assert_eq!(ime.text(), "但是到底是对是错");

        // Multiline Cmd+Left / Cmd+Right / Shift selection & triple-click line selection
        let mut multi = ImeSafetyMachine::with_text("第一行 hello world\n第二行测试\n第三行");
        let mut med = ComposerEditorState::new();
        let line2_mid = "第一行 hello world\n第二".len();
        med.set_cursor_byte(&mut multi, line2_mid, false);
        med.move_line_start(&mut multi, true);
        assert_eq!(med.selected_text(&multi), Some("第二"));
        med.move_line_end(&mut multi, false);
        assert_eq!(multi.cursor_index, "第一行 hello world\n第二行测试".len());

        let line2_range = med.select_line_at(&mut multi, line2_mid);
        assert_eq!(&multi.text()[line2_range], "第二行测试");
        assert_eq!(med.selected_text(&multi), Some("第二行测试"));

        // Double-click word selection on mixed ASCII + CJK
        let hello_pos = "第一行 he".len();
        let word_range = med.select_word_at(&mut multi, hello_pos);
        assert_eq!(&multi.text()[word_range], "hello");

        // delete_to_line_start removes only current line prefix and supports undo
        med.set_cursor_byte(&mut multi, "第一行 hello world\n第二行".len(), false);
        med.delete_to_line_start(&mut multi);
        assert_eq!(multi.text(), "第一行 hello world\n测试\n第三行");
        assert!(med.undo(&mut multi));
        assert_eq!(multi.text(), "第一行 hello world\n第二行测试\n第三行");

        // delete_prev_word removes preceding word atomically
        med.set_cursor_byte(&mut multi, "第一行 hello world".len(), false);
        med.delete_prev_word(&mut multi);
        assert_eq!(multi.text(), "第一行 hello \n第二行测试\n第三行");
    }

    #[std::prelude::v1::test]
    fn replace_utf8_range_delete_next_word_and_noop_undo_guard() {
        let mut ime = ImeSafetyMachine::with_text("你好世界 hello world");
        let mut ed = ComposerEditorState::new();

        // No-op backspace at offset 0 and no-op delete at end must not pollute undo stack
        ime.cursor_index = 0;
        ed.backspace_or_delete_sel(&mut ime);
        assert!(!ed.undo(&mut ime));
        ime.cursor_index = ime.text().len();
        ed.delete_forward(&mut ime);
        assert!(!ed.undo(&mut ime));

        // Partial CJK range deletion via replace_utf8_range + undo restoration
        let s = "你".len();
        let e = "你好世".len();
        assert!(ed.replace_utf8_range(&mut ime, s, e, ""));
        assert_eq!(ime.text(), "你界 hello world");
        assert_eq!(ime.cursor_index, s);
        assert!(ed.undo(&mut ime));
        assert_eq!(ime.text(), "你好世界 hello world");

        // delete_next_word removes following word and deletes active selection first
        ime.cursor_index = "你好世界 ".len();
        ed.delete_next_word(&mut ime);
        assert_eq!(ime.text(), "你好世界  world");

        ed.set_selection_range(&mut ime, 0, "你好".len());
        ed.delete_next_word(&mut ime);
        assert_eq!(ime.text(), "世界  world");
    }
}
