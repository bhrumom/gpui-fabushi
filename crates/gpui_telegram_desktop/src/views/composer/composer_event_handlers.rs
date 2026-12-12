//! Event, keyboard, autocomplete, action handlers, and Hermes overlay builders for `CanonicalComposer`.

use std::path::PathBuf;

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::theme::TdesktopThemePalette;
use crate::views::canonical_composer::{
    BotSlashCommandItem, CanonicalComposer, HermesSlashOption, SelectorTabKind,
};
use crate::views::composer::composer_ui::ComposerBarAction;
use crate::views::composer::editor_state::detect_autocomplete_trigger;
use crate::views::composer::field_autocomplete::{
    AutocompleteChooseMethod, BotCommandRow, MentionRow,
};
use crate::views::composer::popups_ui::{render_autocomplete_popup, ComposerPopupAction};
use crate::views::composer::selector_ui::SelectorUiAction;
use crate::views::composer::{AttachmentKind, KeyAction, TextStyleKind};

/// Formats the inserted mention token when accepting an `@` autocomplete row (`PAIR-16`).
///
/// - `@everyone` always inserts `"@everyone "`.
/// - When `openbot_chips` is `true`, inserts an atomic OpenBot `ReferenceChip` token
///   `@[Display Name](agent|member:<id>) ` so inline `24px` chips, atomic Backspace, and
///   channel routing markers work end-to-end.
/// - Otherwise preserves classic Telegram `@username ` insertion.
pub fn format_mention_insertion_token(m: &MentionRow, openbot_chips: bool) -> String {
    if m.is_everyone() {
        return "@everyone ".to_string();
    }
    let clean_un = m.username.trim().trim_start_matches('@');
    if openbot_chips {
        let label = if !m.name.trim().is_empty() {
            m.name.trim()
        } else if !clean_un.is_empty() {
            clean_un
        } else {
            "user"
        };
        let kind = if m.is_bot { "agent" } else { "member" };
        let id = if m.user_id > 0 {
            m.user_id.to_string()
        } else if !clean_un.is_empty() {
            clean_un.to_string()
        } else {
            label.to_string()
        };
        format!("@[{label}]({kind}:{id}) ")
    } else if !clean_un.is_empty() {
        format!("@{clean_un} ")
    } else {
        format!("@{} ", m.name.trim())
    }
}

/// Returns `true` only when `s` consists solely of Unicode Emoji characters (plus optional
/// variation selectors / ZWJ / skin-tone modifiers) and contains at least one actual emoji symbol.
/// Prevents CJK characters (e.g. "你", "你好") and punctuation from mistakenly opening the Sticker bar.
fn is_emoji_only_sticker_query(s: &str) -> bool {
    let mut has_emoji = false;
    let mut count = 0usize;
    for c in s.chars() {
        let cp = c as u32;
        let is_modifier = matches!(cp, 0xFE0E..=0xFE0F | 0x200D | 0x20E3 | 0x1F3FB..=0x1F3FF);
        let is_emoji = matches!(
            cp,
            0x1F300..=0x1F5FF
                | 0x1F600..=0x1F64F
                | 0x1F680..=0x1F6FF
                | 0x1F700..=0x1F77F
                | 0x1F780..=0x1F7FF
                | 0x1F800..=0x1F8FF
                | 0x1F900..=0x1F9FF
                | 0x1FA00..=0x1FAFF
                | 0x2600..=0x26FF
                | 0x2700..=0x27BF
                | 0x1F1E6..=0x1F1FF
                | 0x231A..=0x231B
                | 0x23E9..=0x23F3
                | 0x23F8..=0x23FA
                | 0x25AA..=0x25AB
                | 0x25B6
                | 0x25C0
                | 0x25FB..=0x25FE
                | 0x2B05..=0x2B07
                | 0x2B1B..=0x2B1C
                | 0x2B50
                | 0x2B55
                | 0x3030
                | 0x303D
                | 0x3297
                | 0x3299
        );
        if is_emoji {
            has_emoji = true;
            count += 1;
        } else if is_modifier {
            continue;
        } else {
            return false;
        }
        if count > 3 {
            return false;
        }
    }
    has_emoji
}

impl CanonicalComposer {
    pub fn sync_autocomplete(&mut self) {
        let cur = self.ime_machine.cursor_index;
        let text = self.ime_machine.text().to_string();
        if !self.is_compose_isolated {
            if let Some((bot, q)) =
                crate::views::composer::editor_state::parse_inline_bot_query_prefix(&text)
            {
                self.bot_ac_visible = false;
                self.bot_ac_matches.clear();
                self.bot_ac_pinned_by_button = false;
                self.hermes_ac_visible = false;
                self.hermes_ac_matches.clear();
                self.hermes_ac_pinned_by_button = false;
                self.dollar_ac_visible = false;
                self.dollar_ac_matches.clear();
                self.context_ref_hint_open = false;
                self.autocomplete.hide();
                let changed = self
                    .inline_bot_query_active
                    .as_ref()
                    .map_or(true, |(b, prev_q)| !b.eq_ignore_ascii_case(&bot) || prev_q != &q);
                if changed {
                    self.inline_bot_query_active = Some((bot.clone(), q.clone()));
                    self.inline_bot_loading = true;
                    self.inline_bot_selected = 0;
                    self.pending_inline_bot_fetch = Some((bot, q, None));
                }
                self.sync_bot_menu_compact_state(None);
                return;
            }
        }
        if self.inline_bot_query_active.is_some() {
            self.clear_inline_bot_state();
        }
        if let Some((trigger, token, _)) = detect_autocomplete_trigger(&text, cur) {
            if trigger == '/' {
                let q = token.trim_start_matches('/').to_ascii_lowercase();
                let (cmd_q, bot_q) = q
                    .split_once('@')
                    .map(|(c, b)| (c, Some(b)))
                    .unwrap_or((q.as_str(), None));
                self.bot_ac_pinned_by_button = false;
                self.hermes_ac_pinned_by_button = false;
                if !self.bot_slash_commands.is_empty()
                    || (!self.hermes_slash_enabled && !self.fapp_slash_commands.is_empty())
                {
                    let mut prefix = Vec::new();
                    let mut substr = Vec::new();
                    let mut seen_cmds = std::collections::HashSet::new();
                    for cmd in self
                        .bot_slash_commands
                        .iter()
                        .chain(self.fapp_slash_commands.iter())
                    {
                        let clean = cmd.command.trim().trim_start_matches('/').to_ascii_lowercase();
                        if !seen_cmds.insert(clean.clone()) {
                            continue;
                        }
                        let bot_uname = cmd
                            .bot_username
                            .trim()
                            .trim_start_matches('@')
                            .to_ascii_lowercase();
                        if let Some(bq) = bot_q {
                            if !bq.is_empty() && !bot_uname.starts_with(bq) && !bot_uname.contains(bq) {
                                continue;
                            }
                        }
                        if cmd_q.is_empty() || clean.starts_with(cmd_q) {
                            prefix.push(cmd.clone());
                        } else if clean.contains(cmd_q)
                            || cmd.description.to_ascii_lowercase().contains(cmd_q)
                        {
                            substr.push(cmd.clone());
                        }
                    }
                    prefix.extend(substr);
                    self.bot_ac_matches = prefix;
                    if self.bot_ac_selected >= self.bot_ac_matches.len() {
                        self.bot_ac_selected = 0;
                    }
                    self.bot_ac_visible = !self.bot_ac_matches.is_empty();
                    self.hermes_ac_visible = false;
                    self.hermes_ac_matches.clear();
                    self.context_ref_hint_open = false;
                    self.autocomplete.hide();
                } else if self.hermes_slash_enabled {
                    let mut exact = Vec::new();
                    let mut alias = Vec::new();
                    let mut substr = Vec::new();
                    for cmd in &self.hermes_commands {
                        if q.is_empty() || cmd.name.starts_with(&q) {
                            exact.push(cmd.clone());
                        } else if cmd.aliases.iter().any(|a| a.to_ascii_lowercase().starts_with(&q)) {
                            alias.push(cmd.clone());
                        } else if cmd.name.contains(&q)
                            || cmd.description.to_ascii_lowercase().contains(&q)
                            || cmd.category.to_ascii_lowercase().contains(&q)
                        {
                            substr.push(cmd.clone());
                        }
                    }
                    for fapp_cmd in &self.fapp_slash_commands {
                        let clean = fapp_cmd
                            .command
                            .trim()
                            .trim_start_matches('/')
                            .to_ascii_lowercase();
                        let opt = crate::views::canonical_composer::HermesSlashOption {
                            name: clean.clone(),
                            slash_name: format!("/{clean}"),
                            aliases: Vec::new(),
                            syntax: format!("/{clean}"),
                            category: "app".to_string(),
                            description: fapp_cmd.description.clone(),
                            accepts_args: true,
                        };
                        if q.is_empty() || clean.starts_with(&q) {
                            exact.push(opt);
                        } else if clean.contains(&q)
                            || fapp_cmd.description.to_ascii_lowercase().contains(&q)
                        {
                            substr.push(opt);
                        }
                    }
                    exact.extend(alias);
                    exact.extend(substr);
                    self.hermes_ac_matches = exact;
                    if self.hermes_ac_selected >= self.hermes_ac_matches.len() {
                        self.hermes_ac_selected = 0;
                    }
                    self.hermes_ac_visible = !self.hermes_ac_matches.is_empty();
                    self.bot_ac_visible = false;
                    self.bot_ac_matches.clear();
                    self.context_ref_hint_open = false;
                    self.autocomplete.bot_command_rows = self
                        .hermes_ac_matches
                        .iter()
                        .take(12)
                        .map(|c| BotCommandRow {
                            command: c.slash_name.clone(),
                            description: format!("[{}] {}", c.category, c.description),
                            bot_user_id: 0,
                        })
                        .collect();
                    self.autocomplete.show_filtered(&token);
                } else {
                    self.bot_ac_visible = false;
                    self.bot_ac_matches.clear();
                    self.hermes_ac_visible = false;
                    self.hermes_ac_matches.clear();
                    self.context_ref_hint_open = false;
                    self.autocomplete.hide();
                }
            } else if trigger == '$' {
                let q = token.trim_start_matches('$').to_ascii_lowercase();
                self.bot_ac_visible = false;
                self.bot_ac_matches.clear();
                self.bot_ac_pinned_by_button = false;
                self.hermes_ac_visible = false;
                self.hermes_ac_matches.clear();
                self.hermes_ac_pinned_by_button = false;
                self.context_ref_hint_open = false;
                self.autocomplete.hide();
                if !self.bot_dollar_items.is_empty() {
                    let mut prefix = Vec::new();
                    let mut substr = Vec::new();
                    for item in &self.bot_dollar_items {
                        let clean = item.token.trim().trim_start_matches('$').to_ascii_lowercase();
                        if q.is_empty() || clean.starts_with(&q) {
                            prefix.push(item.clone());
                        } else if clean.contains(&q)
                            || item.title.to_ascii_lowercase().contains(&q)
                            || item.subtitle.to_ascii_lowercase().contains(&q)
                        {
                            substr.push(item.clone());
                        }
                    }
                    prefix.extend(substr);
                    self.dollar_ac_matches = prefix;
                    if self.dollar_ac_selected >= self.dollar_ac_matches.len() {
                        self.dollar_ac_selected = 0;
                    }
                    self.dollar_ac_visible = !self.dollar_ac_matches.is_empty();
                } else {
                    self.dollar_ac_visible = false;
                    self.dollar_ac_matches.clear();
                }
            } else if trigger == '@' {
                self.bot_ac_visible = false;
                self.bot_ac_matches.clear();
                self.bot_ac_pinned_by_button = false;
                self.hermes_ac_visible = false;
                self.hermes_ac_matches.clear();
                self.hermes_ac_pinned_by_button = false;
                self.dollar_ac_visible = false;
                self.dollar_ac_matches.clear();
                self.context_ref_hint_open = true;
                self.autocomplete.show_filtered(&token);
            } else if trigger == '#' {
                self.bot_ac_visible = false;
                self.bot_ac_matches.clear();
                self.bot_ac_pinned_by_button = false;
                self.hermes_ac_visible = false;
                self.hermes_ac_matches.clear();
                self.hermes_ac_pinned_by_button = false;
                self.dollar_ac_visible = false;
                self.dollar_ac_matches.clear();
                self.context_ref_hint_open = false;
                self.autocomplete.show_filtered(&token);
            } else {
                self.bot_ac_visible = false;
                self.bot_ac_matches.clear();
                self.bot_ac_pinned_by_button = false;
                self.hermes_ac_visible = false;
                self.hermes_ac_matches.clear();
                self.hermes_ac_pinned_by_button = false;
                self.dollar_ac_visible = false;
                self.dollar_ac_matches.clear();
                self.context_ref_hint_open = false;
                self.autocomplete.hide();
            }
        } else {
            if !(self.bot_ac_pinned_by_button && text.is_empty() && !self.bot_slash_commands.is_empty()) {
                self.bot_ac_visible = false;
                self.bot_ac_matches.clear();
                self.bot_ac_pinned_by_button = false;
            }
            if !(self.hermes_ac_pinned_by_button
                && text.is_empty()
                && self.hermes_slash_enabled
                && self.bot_slash_commands.is_empty())
            {
                self.hermes_ac_visible = false;
                self.hermes_ac_matches.clear();
                self.hermes_ac_pinned_by_button = false;
            }
            self.dollar_ac_visible = false;
            self.dollar_ac_matches.clear();
            self.context_ref_hint_open = false;
            let trimmed = text.trim();
            if self.suggest_stickers_by_emoji
                && !trimmed.is_empty()
                && is_emoji_only_sticker_query(trimmed)
            {
                let mut rows: Vec<crate::views::composer::field_autocomplete::StickerRow> = self
                    .stickers_list
                    .recent_stickers
                    .iter()
                    .chain(self.stickers_list.favorite_stickers.iter())
                    .filter(|s| s.alt_emoticon == trimmed)
                    .map(|s| crate::views::composer::field_autocomplete::StickerRow {
                        document_id: if s.document_id != 0 { s.document_id } else { s.id },
                        emoji: s.alt_emoticon.clone(),
                    })
                    .collect();
                if rows.is_empty() {
                    rows.push(crate::views::composer::field_autocomplete::StickerRow {
                        document_id: 1,
                        emoji: trimmed.to_string(),
                    });
                }
                self.autocomplete.sticker_rows = rows;
                self.autocomplete.autocomplete_type =
                    crate::views::composer::field_autocomplete::AutocompleteType::Stickers;
                self.autocomplete.filter = trimmed.to_string();
                self.autocomplete.is_open = true;
                self.autocomplete.selected_index = 0;
            } else {
                self.autocomplete.hide();
            }
        }
        self.sync_bot_menu_compact_state(None);
    }

    pub fn select_dollar_autocomplete_index(&mut self, idx: usize) {
        self.ime_machine.on_ime_cancel();
        if let Some(item) = self.dollar_ac_matches.get(idx).cloned() {
            let clean = item.token.trim().trim_start_matches('$');
            let insert = format!("${clean} ");
            let cur = self.ime_machine.cursor_index;
            let text = self.ime_machine.text().to_string();
            if matches!(detect_autocomplete_trigger(&text, cur), Some(('$', _, _))) {
                self.replace_active_trigger_token(&insert);
            } else {
                self.editor.insert_at_cursor(&mut self.ime_machine, &insert);
            }
            self.dollar_ac_visible = false;
            self.dollar_ac_matches.clear();
            self.dollar_ac_selected = 0;
            self.sync_bot_menu_compact_state(None);
        }
    }

    pub fn select_bot_autocomplete_index(&mut self, idx: usize) {
        self.ime_machine.on_ime_cancel();
        if let Some(cmd) = self.bot_ac_matches.get(idx).cloned() {
            let clean = cmd.command.trim().trim_start_matches('/');
            let bot_clean = cmd.bot_username.trim().trim_start_matches('@');
            let insert = if self.append_bot_username_on_slash && !bot_clean.is_empty() {
                format!("/{clean}@{bot_clean} ")
            } else {
                format!("/{clean} ")
            };
            let cur = self.ime_machine.cursor_index;
            let text = self.ime_machine.text().to_string();
            if matches!(detect_autocomplete_trigger(&text, cur), Some(('/', _, _))) {
                self.replace_active_trigger_token(&insert);
            } else {
                self.editor.insert_at_cursor(&mut self.ime_machine, &insert);
            }
            self.bot_ac_visible = false;
            self.bot_ac_matches.clear();
            self.bot_ac_selected = 0;
            self.bot_ac_pinned_by_button = false;
            self.sync_bot_menu_compact_state(None);
        }
    }

    pub fn select_inline_bot_result_index(&mut self, idx: usize) {
        if let (Some((bot, query)), Some(item)) = (
            self.inline_bot_query_active.clone(),
            self.inline_bot_results.get(idx).cloned(),
        ) {
            let qid = self.inline_bot_query_id.clone();
            self.pending_inline_bot_choose = Some((bot, qid, query, item));
            self.clear_inline_bot_state();
        }
    }

    pub fn select_hermes_autocomplete_index(&mut self, idx: usize) {
        self.ime_machine.on_ime_cancel();
        if let Some(cmd) = self.hermes_ac_matches.get(idx).cloned() {
            let suffix = if cmd.accepts_args { " " } else { "" };
            self.replace_active_trigger_token(&format!("{}{}", cmd.slash_name, suffix));
            self.hermes_ac_visible = false;
            self.hermes_ac_matches.clear();
            self.hermes_ac_selected = 0;
            self.hermes_ac_pinned_by_button = false;
            self.sync_bot_menu_compact_state(None);
        }
    }

    pub fn handle_hermes_autocomplete_nav(&mut self, key: &str, is_shift: bool) -> bool {
        if self.ime_machine.is_composing() && key != "escape" {
            return false;
        }
        if self.inline_bot_query_active.is_some() {
            let len = self.inline_bot_results.len();
            match key {
                "up" if len > 0 => {
                    self.inline_bot_selected = if self.inline_bot_selected == 0 {
                        len.saturating_sub(1)
                    } else {
                        self.inline_bot_selected - 1
                    };
                    return true;
                }
                "down" if len > 0 => {
                    self.inline_bot_selected = (self.inline_bot_selected + 1) % len;
                    return true;
                }
                "enter" if !is_shift && len > 0 => {
                    let idx = self.inline_bot_selected.min(len.saturating_sub(1));
                    self.select_inline_bot_result_index(idx);
                    return true;
                }
                "escape" => {
                    self.clear_inline_bot_state();
                    return true;
                }
                _ => {}
            }
        }
        if self.dollar_ac_visible && !self.dollar_ac_matches.is_empty() {
            let len = self.dollar_ac_matches.len();
            match key {
                "up" => {
                    self.dollar_ac_selected = if self.dollar_ac_selected == 0 {
                        len.saturating_sub(1)
                    } else {
                        self.dollar_ac_selected - 1
                    };
                    return true;
                }
                "down" => {
                    self.dollar_ac_selected = (self.dollar_ac_selected + 1) % len;
                    return true;
                }
                "tab" => {
                    let idx = self.dollar_ac_selected.min(len.saturating_sub(1));
                    self.select_dollar_autocomplete_index(idx);
                    return true;
                }
                "enter" if !is_shift => {
                    let idx = self.dollar_ac_selected.min(len.saturating_sub(1));
                    self.select_dollar_autocomplete_index(idx);
                    return true;
                }
                "escape" => {
                    self.dollar_ac_visible = false;
                    self.dollar_ac_matches.clear();
                    self.dollar_ac_selected = 0;
                    return true;
                }
                _ => {}
            }
        }
        if self.autocomplete.is_open && !self.autocomplete.mention_rows.is_empty() {
            match key {
                "up" => {
                    self.autocomplete.move_selection("Up");
                    return true;
                }
                "down" => {
                    self.autocomplete.move_selection("Down");
                    return true;
                }
                "tab" => {
                    let sel = self.autocomplete.selected_index.max(0) as usize;
                    if let Some(m) = self.autocomplete.mention_rows.get(sel) {
                        let insert = format_mention_insertion_token(m, self.palette.is_apple_style());
                        self.replace_active_trigger_token(&insert);
                        self.autocomplete.hide();
                        return true;
                    }
                }
                "enter" if !is_shift => {
                    let sel = self.autocomplete.selected_index.max(0) as usize;
                    if let Some(m) = self.autocomplete.mention_rows.get(sel) {
                        let insert = format_mention_insertion_token(m, self.palette.is_apple_style());
                        self.replace_active_trigger_token(&insert);
                        self.autocomplete.hide();
                        return true;
                    }
                }
                "escape" => {
                    self.autocomplete.hide();
                    return true;
                }
                _ => {}
            }
        }
        if self.bot_ac_visible && !self.bot_ac_matches.is_empty() {
            let len = self.bot_ac_matches.len();
            match key {
                "up" => {
                    self.bot_ac_selected = if self.bot_ac_selected == 0 {
                        len.saturating_sub(1)
                    } else {
                        self.bot_ac_selected - 1
                    };
                    return true;
                }
                "down" => {
                    self.bot_ac_selected = (self.bot_ac_selected + 1) % len;
                    return true;
                }
                "tab" => {
                    let idx = self.bot_ac_selected.min(len.saturating_sub(1));
                    self.select_bot_autocomplete_index(idx);
                    return true;
                }
                "enter" if !is_shift => {
                    let idx = self.bot_ac_selected.min(len.saturating_sub(1));
                    self.select_bot_autocomplete_index(idx);
                    return true;
                }
                "escape" => {
                    self.bot_ac_visible = false;
                    self.bot_ac_matches.clear();
                    self.bot_ac_selected = 0;
                    self.bot_ac_pinned_by_button = false;
                    return true;
                }
                _ => {}
            }
        } else if self.hermes_slash_enabled
            && self.bot_slash_commands.is_empty()
            && self.hermes_ac_visible
            && !self.hermes_ac_matches.is_empty()
        {
            let len = self.hermes_ac_matches.len();
            match key {
                "up" => {
                    self.hermes_ac_selected = if self.hermes_ac_selected == 0 {
                        len.saturating_sub(1)
                    } else {
                        self.hermes_ac_selected - 1
                    };
                    self.autocomplete.move_selection("Up");
                    return true;
                }
                "down" => {
                    self.hermes_ac_selected = (self.hermes_ac_selected + 1) % len;
                    self.autocomplete.move_selection("Down");
                    return true;
                }
                "tab" => {
                    let idx = self.hermes_ac_selected.min(len.saturating_sub(1));
                    self.select_hermes_autocomplete_index(idx);
                    return true;
                }
                "enter" if !is_shift => {
                    let idx = self.hermes_ac_selected.min(len.saturating_sub(1));
                    self.select_hermes_autocomplete_index(idx);
                    return true;
                }
                "escape" => {
                    self.hermes_ac_visible = false;
                    self.hermes_ac_matches.clear();
                    self.hermes_ac_pinned_by_button = false;
                    self.context_ref_hint_open = false;
                    self.autocomplete.hide();
                    return true;
                }
                _ => {}
            }
        } else if self.context_ref_hint_open && key == "escape" {
            self.context_ref_hint_open = false;
            self.autocomplete.hide();
            return true;
        }
        false
    }

    fn apply_style_wrap(&mut self, style: TextStyleKind) {
        match style {
            TextStyleKind::ClearFormatting => {
                if let Some((start, end)) = self.editor.selected_range(self.ime_machine.cursor_index) {
                    let selected = self.ime_machine.text_buffer[start..end].to_string();
                    let stripped = crate::views::stage::entities::strip_composer_formatting(&selected);
                    self.editor.push_undo(&self.ime_machine);
                    self.ime_machine.text_buffer.replace_range(start..end, &stripped);
                    self.ime_machine.cursor_index = start + stripped.len();
                    self.editor.selection_anchor = None;
                } else {
                    let full = self.ime_machine.text_buffer.clone();
                    let stripped = crate::views::stage::entities::strip_composer_formatting(&full);
                    if stripped != full {
                        self.editor.push_undo(&self.ime_machine);
                        self.ime_machine.text_buffer = stripped;
                        self.ime_machine.cursor_index = self.ime_machine.text_buffer.len();
                    }
                }
                self.formatting_bar.toggle_style(TextStyleKind::ClearFormatting);
                return;
            }
            TextStyleKind::Blockquote => {
                if let Some((start, end)) = self.editor.selected_range(self.ime_machine.cursor_index) {
                    let selected = self.ime_machine.text_buffer[start..end].to_string();
                    let quoted = selected
                        .split('\n')
                        .map(|l| format!("> {l}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    self.editor.push_undo(&self.ime_machine);
                    self.ime_machine.text_buffer.replace_range(start..end, &quoted);
                    self.ime_machine.cursor_index = start + quoted.len();
                    self.editor.selection_anchor = None;
                } else {
                    self.editor.insert_at_cursor(&mut self.ime_machine, "> ");
                }
                self.formatting_bar.toggle_style(style);
                return;
            }
            TextStyleKind::PreCode => {
                self.editor.wrap_selection(&mut self.ime_machine, "```\n", "\n```");
                self.formatting_bar.toggle_style(style);
                return;
            }
            _ => {}
        }
        let (pre, suf) = match style {
            TextStyleKind::Bold => ("**", "**"),
            TextStyleKind::Italic => ("*", "*"),
            TextStyleKind::Underline => ("<u>", "</u>"),
            TextStyleKind::Strikethrough => ("~~", "~~"),
            TextStyleKind::Monospace => ("`", "`"),
            TextStyleKind::Spoiler => ("||", "||"),
            TextStyleKind::Link => ("[", "](https://)"),
            TextStyleKind::Blockquote | TextStyleKind::PreCode | TextStyleKind::ClearFormatting => {
                unreachable!()
            }
        };
        self.editor.wrap_selection(&mut self.ime_machine, pre, suf);
        self.formatting_bar.toggle_style(style);
    }

    pub(crate) fn replace_active_trigger_token(&mut self, replacement: &str) {
        let text = self.ime_machine.text().to_string();
        let cur = crate::views::composer::editor_state::clamp_char_boundary(
            &text,
            self.ime_machine.cursor_index,
        );
        if let Some((_trig, _tok, start)) = detect_autocomplete_trigger(&text, cur) {
            self.editor.push_undo(&self.ime_machine);
            self.ime_machine.text_buffer.replace_range(start..cur, replacement);
            self.ime_machine.cursor_index = start + replacement.len();
            self.editor.selection_anchor = None;
        } else {
            self.editor.insert_at_cursor(&mut self.ime_machine, replacement);
        }
        self.autocomplete.hide();
    }

    /// Handles focus loss / blur on the composer: cancels any active IME composition
    /// and clears `is_input_focused` (`UI-F12-05`), while preserving open autocomplete popups
    /// across transient overlay focus transfers (such as `QuickDrawerSearch`).
    pub fn on_focus_lost(&mut self) -> bool {
        let mut changed = false;
        if self.ime_machine.is_composing() {
            self.ime_machine.on_ime_cancel();
            changed = true;
        }
        if self.is_input_focused {
            self.is_input_focused = false;
            changed = true;
        }
        changed
    }

    pub fn stage_attachments(&mut self, paths: Vec<PathBuf>) -> usize {
        let mut added = 0usize;
        for p in paths {
            if !self.editor.attachments.contains(&p) {
                self.editor.attachments.push(p);
                added += 1;
            }
        }
        if let Some(first) = self.editor.attachments.first() {
            self.submitted_attachment = Some(first.display().to_string());
        }
        added
    }

    pub fn submit_primary(&mut self) {
        let msg = self.text().trim().to_string();
        if let Some((edit_id, _)) = self.editing_message.take() {
            if !msg.is_empty() {
                self.pending_edit_commit = Some((edit_id, msg));
            }
            self.clear();
            return;
        }
        if !self.editor.attachments.is_empty() {
            let paths = std::mem::take(&mut self.editor.attachments);
            self.submitted_attachment = Some(paths[0].display().to_string());
            self.pending_attached_files = Some(paths);
            self.pending_attached_caption = (!msg.is_empty()).then_some(msg);
            self.clear();
            return;
        }
        if !msg.is_empty() {
            self.submitted_message = Some(msg);
            self.clear();
        }
    }

    fn prompt_native_files(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |weak_this: WeakEntity<Self>, app: &mut AsyncApp| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = weak_this.update(app, |this, cx| {
                    if !paths.is_empty() {
                        this.stage_attachments(paths);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn handle_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let cmd = ks.modifiers.platform || ks.modifiers.control;
        let shift = ks.modifiers.shift;
        let alt = ks.modifiers.alt;

        if self.voice_gesture.is_recording() {
            if ks.key == "escape" {
                self.handle_bar_action(ComposerBarAction::CancelVoice, cx);
                cx.stop_propagation();
                return;
            }
            if ks.key == "enter" && !shift && self.voice_gesture.is_locked() {
                self.handle_bar_action(ComposerBarAction::SendVoice, cx);
                cx.stop_propagation();
                return;
            }
        }

        if self.editor.selector_search_focused && self.is_emoji_picker_open {
            if ks.key == "escape" {
                self.editor.selector_search_focused = false;
                self.is_emoji_picker_open = false;
            } else if ks.key == "backspace" {
                let mut q = self.tabbed_selector.search_query.clone();
                q.pop();
                self.tabbed_selector.set_search_query(&q);
                self.emoji_list.search(&q);
                self.stickers_list.set_search_query(&q);
                self.gifs_list.set_search_query(&q);
                match self.selector_tab {
                    SelectorTabKind::Stickers => {
                        self.pending_refresh_stickers = Some((!q.trim().is_empty()).then_some(q));
                    }
                    SelectorTabKind::Gifs => {
                        self.pending_refresh_gifs = Some(q);
                    }
                    _ => {}
                }
            } else if !cmd {
                if let Some(ref ch) = ks.key_char {
                    let q = format!("{}{}", self.tabbed_selector.search_query, ch);
                    self.tabbed_selector.set_search_query(&q);
                    self.emoji_list.search(&q);
                    self.stickers_list.set_search_query(&q);
                    self.gifs_list.set_search_query(&q);
                    match self.selector_tab {
                        SelectorTabKind::Stickers => {
                            self.pending_refresh_stickers = Some((!q.trim().is_empty()).then_some(q));
                        }
                        SelectorTabKind::Gifs => {
                            self.pending_refresh_gifs = Some(q);
                        }
                        _ => {}
                    }
                } else {
                    return;
                }
            } else {
                return;
            }
            cx.notify();
            cx.stop_propagation();
            return;
        }

        if !self.is_input_focused {
            return;
        }

        if cmd {
            match ks.key.as_str() {
                "a" if !shift => {
                    if self.ime_machine.is_composing() {
                        self.ime_machine.on_ime_cancel();
                    }
                    self.finish_text_selection_drag();
                    self.editor.select_all(&mut self.ime_machine);
                }
                "c" => {
                    if let Some(sel) = self.editor.selected_text(&self.ime_machine) {
                        cx.write_to_clipboard(ClipboardItem::new_string(sel.to_string()));
                    } else {
                        return;
                    }
                }
                "x" if shift => self.apply_style_wrap(TextStyleKind::Strikethrough),
                "x" => {
                    if let Some(sel) = self.editor.selected_text(&self.ime_machine) {
                        cx.write_to_clipboard(ClipboardItem::new_string(sel.to_string()));
                        self.editor.backspace_or_delete_sel(&mut self.ime_machine);
                    }
                }
                "v" => {
                    let pasted_images = super::clipboard_image::read_clipboard_image_paths(cx);
                    if !pasted_images.is_empty() {
                        self.stage_attachments(pasted_images);
                    } else if let Some(clip) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        self.editor.insert_at_cursor(&mut self.ime_machine, &clip);
                    }
                }
                "z" => {
                    if shift {
                        self.editor.redo(&mut self.ime_machine);
                    } else {
                        self.editor.undo(&mut self.ime_machine);
                    }
                }
                "left" => self.editor.move_line_start(&mut self.ime_machine, shift),
                "right" => self.editor.move_line_end(&mut self.ime_machine, shift),
                "up" => self.editor.move_home(&mut self.ime_machine, shift),
                "down" => self.editor.move_end(&mut self.ime_machine, shift),
                "backspace" => {
                    if self.ime_machine.is_composing() {
                        self.ime_machine.on_ime_cancel();
                    } else {
                        self.editor.delete_to_line_start(&mut self.ime_machine);
                    }
                }
                "b" => self.apply_style_wrap(TextStyleKind::Bold),
                "i" => self.apply_style_wrap(TextStyleKind::Italic),
                "u" => self.apply_style_wrap(TextStyleKind::Underline),
                "k" => self.apply_style_wrap(TextStyleKind::Link),
                "m" if shift => self.apply_style_wrap(TextStyleKind::PreCode),
                "m" => self.apply_style_wrap(TextStyleKind::Monospace),
                "p" if shift => self.apply_style_wrap(TextStyleKind::Spoiler),
                "." if shift => self.apply_style_wrap(TextStyleKind::Blockquote),
                "n" if shift => self.apply_style_wrap(TextStyleKind::ClearFormatting),
                _ => return,
            }
            crate::components::ui::notify_caret_activity();
            self.sync_autocomplete();
            cx.notify();
            cx.stop_propagation();
            return;
        }

        if !self.ime_machine.is_composing() {
            if self.dollar_ac_visible && !self.dollar_ac_matches.is_empty() {
                let len = self.dollar_ac_matches.len();
                match ks.key.as_str() {
                    "up" => {
                        self.dollar_ac_selected = if self.dollar_ac_selected == 0 {
                            len.saturating_sub(1)
                        } else {
                            self.dollar_ac_selected - 1
                        };
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    "down" => {
                        self.dollar_ac_selected = (self.dollar_ac_selected + 1) % len;
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    "tab" => {
                        let idx = self.dollar_ac_selected.min(len.saturating_sub(1));
                        self.select_dollar_autocomplete_index(idx);
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    _ => {}
                }
            } else if self.bot_ac_visible && !self.bot_ac_matches.is_empty() {
                let len = self.bot_ac_matches.len();
                match ks.key.as_str() {
                    "up" => {
                        self.bot_ac_selected = if self.bot_ac_selected == 0 {
                            len.saturating_sub(1)
                        } else {
                            self.bot_ac_selected - 1
                        };
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    "down" => {
                        self.bot_ac_selected = (self.bot_ac_selected + 1) % len;
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    "tab" => {
                        let idx = self.bot_ac_selected.min(len.saturating_sub(1));
                        self.select_bot_autocomplete_index(idx);
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    _ => {}
                }
            } else if self.hermes_slash_enabled
                && self.bot_slash_commands.is_empty()
                && self.hermes_ac_visible
                && !self.hermes_ac_matches.is_empty()
            {
                let len = self.hermes_ac_matches.len();
                match ks.key.as_str() {
                    "up" => {
                        self.hermes_ac_selected = if self.hermes_ac_selected == 0 {
                            len.saturating_sub(1)
                        } else {
                            self.hermes_ac_selected - 1
                        };
                        self.autocomplete.move_selection("Up");
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    "down" => {
                        self.hermes_ac_selected = (self.hermes_ac_selected + 1) % len;
                        self.autocomplete.move_selection("Down");
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    "tab" => {
                        let idx = self.hermes_ac_selected.min(len.saturating_sub(1));
                        self.select_hermes_autocomplete_index(idx);
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    _ => {}
                }
            } else if self.autocomplete.is_open {
                match ks.key.as_str() {
                    "up" | "down" => {
                        self.autocomplete.move_selection(if ks.key == "up" { "Up" } else { "Down" });
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    "tab" => {
                        if let Some(chosen) = self.autocomplete.choose_selected(AutocompleteChooseMethod::ByTab) {
                            self.replace_active_trigger_token(&format!("{} ", chosen));
                            cx.notify();
                            cx.stop_propagation();
                            return;
                        }
                    }
                    _ => {}
                }
            }
        }

        match ks.key.as_str() {
            "left" => self.editor.move_left(&mut self.ime_machine, shift, alt),
            "right" => self.editor.move_right(&mut self.ime_machine, shift, alt),
            "up" => self.editor.move_up(&mut self.ime_machine, shift),
            "down" => self.editor.move_down(&mut self.ime_machine, shift),
            "home" => self.editor.move_home(&mut self.ime_machine, shift),
            "end" => self.editor.move_end(&mut self.ime_machine, shift),
            "backspace" => {
                if self.ime_machine.is_composing() {
                    self.ime_machine.on_ime_cancel();
                } else if alt {
                    self.editor.delete_prev_word(&mut self.ime_machine);
                } else {
                    self.editor.backspace_or_delete_sel(&mut self.ime_machine);
                }
            }
            "delete" => self.editor.delete_forward(&mut self.ime_machine),
            "enter" => {
                if !self.ime_machine.is_composing() && !shift {
                    if self.dollar_ac_visible && !self.dollar_ac_matches.is_empty() {
                        let idx = self
                            .dollar_ac_selected
                            .min(self.dollar_ac_matches.len().saturating_sub(1));
                        self.select_dollar_autocomplete_index(idx);
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if self.bot_ac_visible && !self.bot_ac_matches.is_empty() {
                        let idx = self.bot_ac_selected.min(self.bot_ac_matches.len().saturating_sub(1));
                        self.select_bot_autocomplete_index(idx);
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if self.hermes_slash_enabled
                        && self.bot_slash_commands.is_empty()
                        && self.hermes_ac_visible
                        && !self.hermes_ac_matches.is_empty()
                    {
                        let idx = self.hermes_ac_selected.min(self.hermes_ac_matches.len().saturating_sub(1));
                        self.select_hermes_autocomplete_index(idx);
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if self.autocomplete.is_open {
                        if let Some(chosen) = self.autocomplete.choose_selected(AutocompleteChooseMethod::ByEnter) {
                            self.replace_active_trigger_token(&format!("{} ", chosen));
                            cx.notify();
                            cx.stop_propagation();
                            return;
                        }
                    }
                }
                if self.handle_enter(shift) == KeyAction::SendMessage {
                    self.submit_primary();
                }
            }
            "escape" => {
                if self.ime_machine.is_composing() {
                    self.ime_machine.on_ime_cancel();
                    self.sync_autocomplete();
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                self.editor.send_options_open = false;
                self.attachments_drawer.close();
                self.is_emoji_picker_open = false;
                self.bot_ac_visible = false;
                self.bot_ac_matches.clear();
                self.bot_ac_selected = 0;
                self.bot_ac_pinned_by_button = false;
                self.dollar_ac_visible = false;
                self.dollar_ac_matches.clear();
                self.dollar_ac_selected = 0;
                self.hermes_ac_visible = false;
                self.hermes_ac_matches.clear();
                self.hermes_ac_pinned_by_button = false;
                self.context_ref_hint_open = false;
                self.autocomplete.hide();
                self.cancel_reply_or_edit();
                cx.notify();
                cx.stop_propagation();
                return;
            }
            // Printable characters and IME composition flow solely through AppShell::EntityInputHandler
            // so macOS NSTextInputClient never double-inserts characters alongside ks.key_char.
            _ => return,
        }
        crate::components::ui::notify_caret_activity();
        self.sync_autocomplete();
        cx.notify();
        cx.stop_propagation();
    }

    pub(crate) fn handle_bar_action(&mut self, action: ComposerBarAction, cx: &mut Context<Self>) {
        match action {
            ComposerBarAction::CancelContext => self.cancel_reply_or_edit(),
            ComposerBarAction::ClearAttachments => {
                self.editor.attachments.clear();
                self.submitted_attachment = None;
                self.pending_attached_caption = None;
            }
            ComposerBarAction::RemoveAttachment(idx) => {
                if idx < self.editor.attachments.len() {
                    self.editor.attachments.remove(idx);
                }
                self.submitted_attachment = self
                    .editor
                    .attachments
                    .first()
                    .map(|p| p.display().to_string());
                if self.editor.attachments.is_empty() {
                    self.pending_attached_caption = None;
                }
            }
            ComposerBarAction::ToggleAttachments => self.toggle_attachments(),
            ComposerBarAction::ToggleFormatting => self.toggle_formatting(),
            ComposerBarAction::ToggleEmojiPicker => self.toggle_emoji_picker(),
            ComposerBarAction::ToggleBotKeyboard => self.toggle_bot_keyboard(),
            ComposerBarAction::OpenBotMenu => {
                if self.bot_menu_controls.is_active {
                    self.pending_launch_miniapp = Some((
                        self.bot_menu_controls.bot_id,
                        self.bot_menu_controls.bot_username.clone(),
                        String::new(),
                        self.bot_menu_controls.menu_url.clone(),
                    ));
                }
            }
            ComposerBarAction::FocusInput => {
                self.is_input_focused = true;
                self.editor.selector_search_focused = false;
                crate::components::ui::notify_caret_activity();
            }
            ComposerBarAction::SetCursorByte { byte_idx, shift } => {
                self.is_input_focused = true;
                self.editor.selector_search_focused = false;
                if self.ime_machine.is_composing() {
                    self.ime_machine.on_ime_cancel();
                }
                self.editor
                    .set_cursor_byte(&mut self.ime_machine, byte_idx, shift);
                crate::components::ui::notify_caret_activity();
                self.sync_autocomplete();
            }
            ComposerBarAction::BeginTextSelection {
                byte_idx,
                click_count,
                shift,
            } => {
                self.begin_text_selection(byte_idx, click_count, shift);
            }
            ComposerBarAction::SendOrSave => self.submit_primary(),
            ComposerBarAction::OpenSendOptions => {
                self.editor.send_options_open = !self.editor.send_options_open;
            }
            ComposerBarAction::StartVoice(pos) => {
                if !self.voice_gesture.is_recording() {
                    self.start_voice_recording(f32::from(pos.x), f32::from(pos.y));
                    self.voice_press_started_at = Some(std::time::Instant::now());
                }
            }
            ComposerBarAction::MoveVoice(pos) => {
                if self.voice_gesture.is_recording() && !self.voice_gesture.is_locked() {
                    self.move_voice_recording(f32::from(pos.x), f32::from(pos.y));
                }
            }
            ComposerBarAction::ReleaseVoice => {
                if matches!(
                    self.voice_gesture.state,
                    crate::views::composer::voice_gesture::VoiceGestureState::SlideCanceling { .. }
                ) {
                    self.voice_press_started_at = None;
                    self.cancel_voice_recording();
                } else if self.voice_gesture.is_recording() && !self.voice_gesture.is_locked() {
                    let is_quick_click = self
                        .voice_press_started_at
                        .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(350));
                    if is_quick_click {
                        // Click-to-record: lock into hands-free mode until user clicks Send or Cancel.
                        self.lock_voice_recording();
                    } else {
                        self.voice_press_started_at = None;
                        self.end_voice_recording();
                    }
                }
            }
            ComposerBarAction::SendVoice => {
                let accidental_bounce = !self.voice_gesture.is_locked()
                    && self
                        .voice_press_started_at
                        .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(250));
                if !accidental_bounce && self.voice_gesture.is_recording() {
                    self.voice_press_started_at = None;
                    self.send_voice_recording();
                }
            }
            ComposerBarAction::EndVoice => {
                self.voice_press_started_at = None;
                self.end_voice_recording();
            }
            ComposerBarAction::LockVoice => self.lock_voice_recording(),
            ComposerBarAction::CancelVoice => {
                self.voice_press_started_at = None;
                self.cancel_voice_recording();
            }
            ComposerBarAction::CycleSendAs => {
                self.cycle_send_as_peer();
            }
            ComposerBarAction::StopActiveTurn => {
                self.pending_stop_active_turn = true;
            }
            ComposerBarAction::StartLiveVoice => {
                self.pending_live_voice_start = true;
            }
            ComposerBarAction::ToggleModelPicker => {
                self.attachments_drawer.close();
                self.is_emoji_picker_open = false;
                self.editor.send_options_open = false;
                self.pending_toggle_model_picker = true;
            }
            ComposerBarAction::OpenAiProvidersSettings => {
                self.attachments_drawer.close();
                self.is_emoji_picker_open = false;
                self.editor.send_options_open = false;
                self.pending_open_ai_providers_settings = true;
            }
            ComposerBarAction::ToggleContextUsagePopover => {
                self.attachments_drawer.close();
                self.is_emoji_picker_open = false;
                self.editor.send_options_open = false;
                self.pending_toggle_context_popover = true;
            }
            ComposerBarAction::DismissCompactionNotice => {
                if let Some(id) = self
                    .context_usage
                    .as_ref()
                    .and_then(|u| u.compaction_id.clone())
                {
                    self.dismissed_compaction_id = Some(id);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn handle_popup_action(&mut self, action: ComposerPopupAction, cx: &mut Context<Self>) {
        match action {
            ComposerPopupAction::ChooseAutocomplete(txt) => self.replace_active_trigger_token(&txt),
            ComposerPopupAction::ChooseAttachment(kind) => {
                self.attachments_drawer.close();
                match kind {
                    AttachmentKind::PhotoOrVideo
                    | AttachmentKind::DocumentOrFile
                    | AttachmentKind::AudioOrMusic => self.prompt_native_files(cx),
                    AttachmentKind::CreatePoll => self.pending_open_poll_modal = true,
                    AttachmentKind::CreateTodo => self.pending_open_todo_modal = true,
                    AttachmentKind::SendLocation => self.pending_open_location_modal = true,
                    AttachmentKind::ShareContact => self.pending_open_contact_modal = true,
                }
            }
            ComposerPopupAction::ChooseMiniApp(app) => {
                self.attachments_drawer.close();
                self.pending_launch_miniapp = Some((
                    app.bot_id,
                    app.bot_username,
                    app.short_name,
                    app.webview_url,
                ));
            }
            ComposerPopupAction::ApplyFormat(style) => self.apply_style_wrap(style),
            ComposerPopupAction::SendSilent => {
                self.editor.send_options_open = false;
                let msg = self.text().trim().to_string();
                if !msg.is_empty() {
                    self.pending_send_silent = Some(msg);
                    self.clear();
                }
            }
            ComposerPopupAction::ScheduleMessage => {
                self.editor.send_options_open = false;
                let msg = self.text().trim().to_string();
                if !msg.is_empty() {
                    self.pending_open_schedule_modal = Some(msg);
                    self.clear();
                }
            }
            ComposerPopupAction::ClosePopups => {
                self.editor.send_options_open = false;
                self.attachments_drawer.close();
                self.autocomplete.hide();
            }
            ComposerPopupAction::OpenBotAdd(add_act) => {
                use crate::views::composer::popups_ui::ComposerOpenBotAddAction;
                self.attachments_drawer.close();
                match add_act {
                    ComposerOpenBotAddAction::AttachFiles => self.prompt_native_files(cx),
                    ComposerOpenBotAddAction::InsertSkillTrigger => {
                        self.trigger_add_menu_skill_picker();
                    }
                    ComposerOpenBotAddAction::Formatting => self.toggle_formatting(),
                    ComposerOpenBotAddAction::EmojiPicker => self.toggle_emoji_picker(),
                    ComposerOpenBotAddAction::LiveVoice => {
                        self.pending_live_voice_start = true;
                        self.pending_openbot_add_action = Some(add_act);
                    }
                    other => {
                        self.pending_openbot_add_action = Some(other);
                    }
                }
            }
        }
        cx.notify();
    }

    /// Triggers OpenBot's `+ -> $ Skill` picker from the composer add menu, closing the drawer,
    /// focusing the input, spacing `" $"` mid-word when needed, and syncing `$` autocomplete (`PAIR-18`).
    pub fn trigger_add_menu_skill_picker(&mut self) {
        self.attachments_drawer.close();
        self.is_input_focused = true;
        let text = self.ime_machine.text();
        let mut cur = self.ime_machine.cursor_index.min(text.len());
        while cur > 0 && !text.is_char_boundary(cur) {
            cur -= 1;
        }
        let needs_leading_space = text[..cur]
            .chars()
            .next_back()
            .is_some_and(|ch| !ch.is_whitespace());
        let trigger = if needs_leading_space { " $" } else { "$" };
        self.editor.insert_at_cursor(&mut self.ime_machine, trigger);
        self.sync_autocomplete();
    }

    pub(crate) fn handle_selector_action(&mut self, action: SelectorUiAction, cx: &mut Context<Self>) {
        match action {
            SelectorUiAction::SwitchTab(t) => {
                self.selector_tab = match t {
                    0 => SelectorTabKind::Emoji,
                    1 => {
                        let q = self.tabbed_selector.search_query.trim().to_string();
                        self.pending_refresh_stickers = Some((!q.is_empty()).then_some(q));
                        SelectorTabKind::Stickers
                    }
                    _ => {
                        let q = self.tabbed_selector.search_query.trim().to_string();
                        self.pending_refresh_gifs = Some(q);
                        SelectorTabKind::Gifs
                    }
                };
            }
            SelectorUiAction::SelectEmojiSection(sec) => self.emoji_list.switch_section(sec),
            SelectorUiAction::PickEmoji(em) => {
                self.editor.insert_at_cursor(&mut self.ime_machine, &em);
            }
            SelectorUiAction::PickSticker(em) => {
                self.pending_send_sticker_typed = Some(
                    crate::views::composer::selector_ui::PendingStickerSend {
                        file_id: format!("sticker_emoji_{}", em.chars().next().map(|c| c as u32).unwrap_or(0)),
                        emoji: em.clone(),
                        set_name: None,
                        width: 192,
                        height: 192,
                        is_animated: false,
                        is_video: false,
                        mime_type: "image/webp".to_string(),
                    },
                );
                self.submitted_attachment = Some(format!("sticker:{}", em));
                self.is_emoji_picker_open = false;
            }
            SelectorUiAction::PickStickerTyped(sticker) => {
                self.submitted_attachment = Some(format!("sticker:{}", sticker.emoji));
                self.pending_send_sticker_typed = Some(sticker);
                self.is_emoji_picker_open = false;
            }
            SelectorUiAction::PickDice(d) => {
                self.pending_send_dice = Some(d.clone());
                self.submitted_attachment = Some(format!("dice:{}", d));
                self.is_emoji_picker_open = false;
            }
            SelectorUiAction::PickGif(id, url) => {
                self.pending_send_gif = Some((id, url.clone()));
                self.submitted_attachment = Some(format!("gif:{}", id));
                self.is_emoji_picker_open = false;
            }
            SelectorUiAction::PickGifTyped(gif) => {
                self.submitted_attachment = Some(format!("gif:{}", gif.document_id));
                self.pending_send_gif_typed = Some(gif);
                self.is_emoji_picker_open = false;
            }
            SelectorUiAction::SelectStickerSet(id) => self.stickers_list.show_sticker_set(id),
            SelectorUiAction::ToggleInstallStickerSet { set_id, installed } => {
                self.pending_install_sticker_set = Some((set_id, installed));
            }
            SelectorUiAction::PromptCreateStickerSet => {
                self.pending_open_create_sticker_set_modal = true;
                self.is_emoji_picker_open = false;
            }
            SelectorUiAction::PromptUploadGif => {
                self.pending_open_upload_gif_modal = true;
                self.is_emoji_picker_open = false;
            }
            SelectorUiAction::FocusSearch => self.editor.selector_search_focused = true,
            SelectorUiAction::ClearSearch => {
                self.tabbed_selector.set_search_query("");
                self.emoji_list.search("");
                self.stickers_list.set_search_query("");
                self.gifs_list.set_search_query("");
                match self.selector_tab {
                    SelectorTabKind::Stickers => self.pending_refresh_stickers = Some(None),
                    SelectorTabKind::Gifs => self.pending_refresh_gifs = Some(String::new()),
                    _ => {}
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn render_bot_slash_toggle_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let active = self.bot_ac_visible || self.hermes_ac_visible;
        div()
            .id("composer-bot-slash-btn")
            .cursor_pointer()
            .flex_shrink_0()
            .w(px(36.0))
            .h(px(36.0))
            .rounded_full()
            .bg(rgb(if active { pal.accent } else { pal.input_bg }))
            .border_1()
            .border_color(rgb(if active { pal.accent } else { pal.border_fg }))
            .hover(move |s| {
                s.bg(rgb(if active {
                    pal.accent_hover
                } else {
                    pal.menu_hover_bg
                }))
            })
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(15.0))
            .font_weight(FontWeight::BOLD)
            .text_color(rgb(if active { 0xFFFFFF } else { pal.icon_fg }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.toggle_bot_commands_popup();
                    cx.notify();
                }),
            )
            .child("/")
            .into_any_element()
    }

    pub(crate) fn render_autocomplete_overlay(
        &self,
        text: &str,
        cursor: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active_emoji_token = if self.suggest_stickers_by_emoji {
            detect_autocomplete_trigger(text, cursor)
                .and_then(|(ch, tok, _)| if ch == ':' { Some(tok) } else { None })
        } else {
            None
        };
        if let Some((ref bot_uname, ref query_str)) = self.inline_bot_query_active {
            return Some(self.render_inline_bot_results_popup(bot_uname, query_str, cx));
        }
        if self.dollar_ac_visible && !self.dollar_ac_matches.is_empty() {
            let pal = self.palette;
            let is_apple = pal.is_apple_style();
            let ob = pal.openbot_palette();
            let is_dark = pal.mode.is_dark();
            let matches = self.dollar_ac_matches.clone();
            let total_matches = matches.len();
            let sel = self.dollar_ac_selected.min(total_matches.saturating_sub(1));
            let window_start = if total_matches > 7 && sel >= 4 {
                (sel - 3).min(total_matches - 7)
            } else {
                0
            };
            let visible_rows: Vec<(usize, crate::views::drawer::BotFusionDollarCandidate)> = matches
                .into_iter()
                .enumerate()
                .skip(window_start)
                .take(7)
                .collect();
            let bg_c: Rgba = if is_apple {
                if is_dark { rgb(0x121212).into() } else { rgb(0xF8F8FA).into() }
            } else {
                rgb(pal.menu_bg).into()
            };
            let border_c: Rgba = if is_apple {
                if is_dark { rgb(0x222222).into() } else { rgb(0xE6E6EA).into() }
            } else {
                rgb(pal.border_fg).into()
            };
            let row_hover = if is_apple { ob.hover() } else { rgb(pal.menu_hover_bg).into() };
            let row_sel = if is_apple { ob.bg_control_active() } else { rgb(pal.input_bg).into() };
            return Some(
                div()
                    .id("composer-bot-dollar-popup")
                    .mb(px(if is_apple { 4.0 } else { 6.0 }))
                    .when(is_apple, |el| el.w_full().max_h(px(213.0)))
                    .when(!is_apple, |el| el.w(px(380.0)).max_h(px(280.0)).shadow_lg())
                    .overflow_y_scroll()
                    .rounded(px(14.0))
                    .bg(bg_c)
                    .border_1()
                    .border_color(border_c)
                    .p(px(5.0))
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .children(visible_rows.into_iter().map(|(idx, item)| {
                        let is_sel = idx == sel;
                        let token_lbl = format!("${}", item.token.trim().trim_start_matches('$'));
                        div()
                            .id(SharedString::from(format!("bot-dollar-row-{idx}")))
                            .h(px(if is_apple { 29.0 } else { 36.0 }))
                            .px(px(8.0))
                            .rounded(px(7.0))
                            .when(is_sel, |d| d.bg(row_sel))
                            .hover(move |s| s.bg(row_hover))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.select_dollar_autocomplete_index(idx);
                                    this.sync_bot_menu_compact_state(Some(cx));
                                    cx.notify();
                                }),
                            )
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
                                    .gap(px(6.0))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if is_apple {
                                                ob.accent_text()
                                            } else {
                                                rgb(pal.accent).into()
                                            })
                                            .child(token_lbl),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(12.5))
                                            .text_color(if is_apple {
                                                ob.text_primary()
                                            } else {
                                                rgb(pal.text_primary).into()
                                            })
                                            .child(item.title),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(px(5.0))
                                    .bg(if is_apple { ob.bg_control() } else { TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14) })
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_apple { ob.text_muted() } else { rgb(pal.accent).into() })
                                    .child(item.badge),
                            )
                    }))
                    .into_any_element(),
            );
        }
        if self.bot_ac_visible && !self.bot_ac_matches.is_empty() {
            let pal = self.palette;
            let matches = self.bot_ac_matches.clone();
            let total_matches = matches.len();
            let sel = self.bot_ac_selected.min(total_matches.saturating_sub(1));
            let window_start = if total_matches > 8 && sel >= 5 {
                (sel - 4).min(total_matches - 8)
            } else {
                0
            };
            let visible_rows: Vec<(usize, BotSlashCommandItem)> = matches
                .into_iter()
                .enumerate()
                .skip(window_start)
                .take(8)
                .collect();
            Some(
                div()
                    .id("composer-bot-commands-popup")
                    .mb(px(6.0))
                    .w(px(360.0))
                    .max_h(px(260.0))
                    .overflow_y_scroll()
                    .rounded(px(12.0))
                    .bg(rgb(pal.menu_bg))
                    .border_1()
                    .border_color(rgb(pal.border_fg))
                    .shadow_lg()
                    .p(px(6.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(visible_rows.into_iter().map(|(idx, cmd)| {
                        let is_sel = idx == sel;
                        let clean_cmd = cmd.command.trim().trim_start_matches('/');
                        let bot_clean = cmd.bot_username.trim().trim_start_matches('@');
                        let cmd_label = if self.append_bot_username_on_slash && !bot_clean.is_empty() {
                            format!("/{clean_cmd}@{bot_clean}")
                        } else {
                            format!("/{clean_cmd}")
                        };
                        let avatar_col = if cmd.avatar_color != 0 {
                            cmd.avatar_color
                        } else {
                            pal.accent
                        };
                        let initials = if cmd.avatar_initials.trim().is_empty() {
                            cmd.bot_username
                                .chars()
                                .take(2)
                                .collect::<String>()
                                .to_uppercase()
                        } else {
                            cmd.avatar_initials.clone()
                        };
                        div()
                            .id(SharedString::from(format!("bot-slash-row-{idx}")))
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .when(is_sel, |d| d.bg(rgb(pal.input_bg)))
                            .hover(move |s| s.bg(rgb(pal.menu_hover_bg)))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.select_bot_autocomplete_index(idx);
                                    this.sync_bot_menu_compact_state(Some(cx));
                                    cx.notify();
                                }),
                            )
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(rgb(avatar_col))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .child(if initials.is_empty() { "B".to_string() } else { initials }),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(if is_sel { pal.accent } else { pal.text_primary }))
                                    .flex_shrink_0()
                                    .child(cmd_label),
                            )
                            .when(!cmd.description.trim().is_empty(), |row| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_size(px(12.0))
                                        .text_color(rgb(pal.text_secondary))
                                        .truncate()
                                        .child(cmd.description),
                                )
                            })
                    }))
                    .into_any_element(),
            )
        } else if self.hermes_slash_enabled
            && self.bot_slash_commands.is_empty()
            && self.hermes_ac_visible
            && !self.hermes_ac_matches.is_empty()
        {
            let pal = self.palette;
            let matches = self.hermes_ac_matches.clone();
            let total_matches = matches.len();
            let sel = self.hermes_ac_selected.min(total_matches.saturating_sub(1));
            let window_start = if total_matches > 8 && sel >= 5 {
                (sel - 4).min(total_matches - 8)
            } else {
                0
            };
            let visible_rows: Vec<(usize, HermesSlashOption)> = matches
                .into_iter()
                .enumerate()
                .skip(window_start)
                .take(8)
                .collect();
            Some(
                div()
                    .mb(px(6.0))
                    .rounded(px(12.0))
                    .bg(rgb(pal.card_bg))
                    .border_1()
                    .border_color(rgb(pal.border_fg))
                    .p(px(6.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(4.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(pal.accent))
                                    .child(format!(
                                        "Fabushi Slash Commands ({}/{})",
                                        sel + 1,
                                        total_matches
                                    )),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(pal.text_secondary))
                                    .child("↑↓ Select · Tab/Enter Complete · Esc Close"),
                            ),
                    )
                    .children(visible_rows.into_iter().map(|(idx, cmd)| {
                        let is_sel = idx == sel;
                        let cat_color = match cmd.category.as_str() {
                            "Session" => 0x3498DB,
                            "Model & Provider" => 0x9B51E0,
                            "Tools & Skills" => 0x27AE60,
                            "Memory & Persona" => 0xE67E22,
                            "Workflow & Automation" => 0x16A085,
                            "Safety & Control" => 0xE74C3C,
                            "Inspection & Export" => 0x5C7CFA,
                            _ => pal.accent,
                        };
                        div()
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(8.0))
                            .bg(rgb(if is_sel { pal.input_bg } else { pal.card_bg }))
                            .when(is_sel, |d| d.border_1().border_color(rgb(pal.accent)))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.select_hermes_autocomplete_index(idx);
                                    this.sync_bot_menu_compact_state(Some(cx));
                                    cx.notify();
                                }),
                            )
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
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(if is_sel {
                                                pal.accent
                                            } else {
                                                pal.text_primary
                                            }))
                                            .child(cmd.slash_name.clone()),
                                    )
                                    .child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(rgb(pal.window_bg))
                                            .text_xs()
                                            .text_color(rgb(pal.text_secondary))
                                            .child(cmd.syntax.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(pal.text_secondary))
                                            .truncate()
                                            .child(cmd.description.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(6.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(cat_color, 0.16))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(cat_color))
                                    .child(cmd.category.clone()),
                            )
                    }))
                    .into_any_element(),
            )
        } else {
            render_autocomplete_popup(
                &self.autocomplete,
                active_emoji_token.as_deref(),
                &self.palette,
                cx,
                |this, act, cx| this.handle_popup_action(act, cx),
            )
        }
    }

    pub(crate) fn render_context_ref_strip(
        &self,
        context_badges: Vec<(&'static str, String, u32)>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if context_badges.is_empty() && !self.context_ref_hint_open {
            return None;
        }
        let pal = self.palette;
        let quick_refs = [("@file:", 0x2AABEE), ("@dir:", 0x27AE60), ("@diff ", 0xE67E22), ("@url:", 0x9B51E0)];
        Some(
            div()
                .px(px(14.0))
                .py(px(4.0))
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
                .when(!context_badges.is_empty(), |row| {
                    row.child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_secondary))
                            .child("Context Refs:"),
                    )
                    .children(context_badges.into_iter().map(|(kind, tok, col)| {
                        div()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(999.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(col, 0.16))
                            .border_1()
                            .border_color(TdesktopThemePalette::rgba_with_alpha(col, 0.45))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(col))
                            .child(format!("[{}] {}", kind, tok))
                    }))
                })
                .when(self.context_ref_hint_open, |row| {
                    row.children(quick_refs.into_iter().map(|(ins, col)| {
                        let val = ins.to_string();
                        div()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .bg(rgb(pal.input_bg))
                            .border_1()
                            .border_color(TdesktopThemePalette::rgba_with_alpha(col, 0.5))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(col))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.replace_active_trigger_token(&val);
                                    this.context_ref_hint_open = false;
                                    cx.notify();
                                }),
                            )
                            .child(format!("+ {}", ins.trim()))
                    }))
                })
                .into_any_element(),
        )
    }
}
