//! Interactive Fabushi Unified `Cmd/Ctrl+K` Command & Global Search Palette entity (`UI-F07` + `OC-F34`).
//!
//! Converges legacy `GlobalSearchState` onto the single unified
//! [`crate::views::openbot::command_palette::CommandPaletteState`] (`opencode_core::CommandRegistry`
//! + `fuzzy_score` + `DialogSize::Large` + all 7 `PaletteScope`s), feeding live chats, agents,
//! channels, messages, files, and settings straight into `All`/`Sessions`/`QuickOpen`/`Commands`
//! while preserving CJK IME composition (`EntityInputHandler`), debounced remote search, and the
//! `56px` `GlobalSearchPlush` empty state.

use std::ops::Range;

use fabushi_ui_specs::contracts::avatar::AvatarMood;
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::components::avatar::{render_canonical_bot_avatar, render_plush_bot_avatar};
use crate::components::ui::{
    ImeAnchorKey, TextInputController, sanitize_paste_text, utf16_len, utf16_offset_to_utf8,
};
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use crate::views::openbot::agent_studio::{
    GLOBAL_SEARCH_DEBOUNCE_MS, GLOBAL_SEARCH_RESULT_HEIGHT_PX, GlobalSearchResultItem,
    GlobalSearchSectionKind, GlobalSearchState, GlobalSearchTab,
};
use crate::views::openbot::command_palette::{CommandPaletteState, PaletteScope};
use crate::views::sidebar::sidebar_search_view::{snippet_around, split_highlight_segments};

fn now_wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Interactive floating Fabushi `Cmd/Ctrl+K` Command & Search Palette entity mounted at root `AppShell`.
///
/// Shares [`CommandPaletteState`] as its single ranking/scope engine alongside [`UnifiedCommandPalette`],
/// ensuring only ONE command palette experience opens across the desktop app.
pub struct GlobalSearchModal {
    pub state: GlobalSearchState,
    pub unified: CommandPaletteState,
    last_synced_tab: GlobalSearchTab,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub focus_handle: FocusHandle,
    pub ime: TextInputController,
    pub pending_activate: Option<GlobalSearchResultItem>,
    pub pending_close: bool,
    pub pending_remote_search: Option<(u64, String)>,
    pub selected_all: bool,
}

impl GlobalSearchModal {
    pub fn new(
        palette: TdesktopThemePalette,
        language_id: impl Into<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut state = GlobalSearchState::new(false);
        let mut unified = CommandPaletteState::default();
        state.try_open_unified_palette(&mut unified, false);
        let last_synced_tab = state.active_tab;
        Self {
            state,
            unified,
            last_synced_tab,
            palette,
            language_id: language_id.into(),
            focus_handle: cx.focus_handle(),
            ime: TextInputController::new(),
            pending_activate: None,
            pending_close: false,
            pending_remote_search: None,
            selected_all: false,
        }
    }

    /// Synchronizes external `state.active_tab` changes (e.g. `Cmd+Shift+E` -> `Files`) into
    /// `self.unified.scope` so callers writing `modal.state.active_tab` drive the unified scopes.
    fn sync_tab_to_unified_scope(&mut self) {
        if self.state.active_tab != self.last_synced_tab {
            self.last_synced_tab = self.state.active_tab;
            self.unified
                .set_scope(PaletteScope::from_global_search_tab(self.state.active_tab));
        }
    }

    pub fn set_scope(&mut self, scope: PaletteScope) {
        self.unified.set_scope(scope);
        let mapped_tab = scope.to_global_search_tab();
        self.state.active_tab = mapped_tab;
        self.last_synced_tab = mapped_tab;
        self.state.selected_index = self.unified.selected_index;
    }

    pub fn set_items(&mut self, items: Vec<GlobalSearchResultItem>) {
        self.sync_tab_to_unified_scope();
        self.state.results = items;
        self.unified.sync_global_search_items(&self.state.results);
        let len = self.unified.results.len();
        if len == 0 {
            self.state.selected_index = 0;
        } else {
            self.state.selected_index = self.unified.selected_index.min(len - 1);
        }
    }

    pub fn set_theme_and_locale(
        &mut self,
        palette: TdesktopThemePalette,
        language_id: impl Into<String>,
    ) {
        self.palette = palette;
        self.language_id = language_id.into();
    }

    pub fn take_pending_activate(&mut self) -> Option<GlobalSearchResultItem> {
        self.pending_activate.take()
    }

    pub fn take_pending_close(&mut self) -> bool {
        std::mem::take(&mut self.pending_close)
    }

    pub fn take_pending_remote_search(&mut self) -> Option<(u64, String)> {
        self.pending_remote_search.take()
    }

    pub fn apply_remote_results(
        &mut self,
        seq: u64,
        items: Vec<GlobalSearchResultItem>,
        cx: &mut Context<Self>,
    ) -> bool {
        let applied = self.state.apply_remote_results(seq, items);
        if applied {
            self.unified.sync_global_search_items(&self.state.results);
            self.state.selected_index = self.unified.selected_index;
            cx.notify();
        }
        applied
    }

    pub fn fail_remote_search(
        &mut self,
        seq: u64,
        err: impl Into<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let applied = self.state.fail_remote_search(seq, err);
        if applied {
            cx.notify();
        }
        applied
    }

    fn schedule_debounced_remote_search(&mut self, cx: &mut Context<Self>) {
        if self.state.query.trim().is_empty() {
            self.state.remote_error = None;
            self.state.set_searching(false, now_wall_ms());
            return;
        }
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            app.background_executor()
                .timer(std::time::Duration::from_millis(GLOBAL_SEARCH_DEBOUNCE_MS))
                .await;
            let _ = weak.update(app, |this, cx| {
                if let Some(seq) = this.state.begin_remote_search(now_wall_ms()) {
                    this.pending_remote_search = Some((seq, this.state.debounced_query.clone()));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn request_close(&mut self, cx: &mut Context<Self>) {
        self.ime.clear_ime_state();
        self.state.close_palette();
        self.unified.close();
        self.pending_close = true;
        cx.notify();
    }

    pub fn activate_item(&mut self, item: GlobalSearchResultItem, cx: &mut Context<Self>) {
        self.ime.clear_ime_state();
        self.state.last_activated_target_id = Some(item.id.clone());
        self.state.close_palette();
        self.unified.close();
        self.pending_activate = Some(item);
        self.pending_close = true;
        cx.notify();
    }

    fn activate_selected_unified(&mut self, cx: &mut Context<Self>) {
        if let Some(matched) = self.unified.selected_match() {
            let item = self
                .unified
                .resolve_global_search_item_for_entry(&matched.entry);
            self.activate_item(item, cx);
        } else if let Some(item) = self.state.selected_result().cloned() {
            self.activate_item(item, cx);
        }
    }

    fn activate_shortcut_digit(&mut self, digit: usize, cx: &mut Context<Self>) {
        if let Some(matched) = self.unified.result_at_shortcut_digit(digit) {
            let item = self
                .unified
                .resolve_global_search_item_for_entry(&matched.entry);
            self.activate_item(item, cx);
        } else if let Some(item) = self.state.result_at_shortcut_digit(digit).cloned() {
            self.activate_item(item, cx);
        }
    }

    fn apply_query_text(&mut self, next: String, cx: &mut Context<Self>) {
        let now_ms = now_wall_ms();
        let caret_x = next.chars().count() as f64 * 8.0;
        self.state.set_query(next, caret_x, now_ms);
        self.unified.set_query(self.state.query.clone());
        self.state.selected_index = self.unified.selected_index;
        self.ime.clear_preedit();
        self.schedule_debounced_remote_search(cx);
        crate::components::ui::notify_caret_activity();
        cx.notify();
    }

    fn try_unified_shortcut(&mut self, key: &str, is_shift: bool, cx: &mut Context<Self>) -> bool {
        let key_lower = key.to_ascii_lowercase();
        if !matches!(
            key_lower.as_str(),
            "a" | "c" | "x" | "v" | "z" | "y" | "left" | "right" | "up" | "down" | "backspace" | "delete"
        ) {
            return false;
        }
        let clip_text = if key_lower == "v" {
            cx.read_from_clipboard().and_then(|c| c.text())
        } else {
            None
        };
        let mut buf = self.state.query.clone();
        if self.selected_all && key_lower != "a" {
            crate::components::ui::unified_input_select_all(
                cx,
                ImeAnchorKey::GlobalSearchModal,
                &buf,
            );
        }
        let out = crate::components::ui::unified_input_edit(
            cx,
            ImeAnchorKey::GlobalSearchModal,
            &mut buf,
            |st, text| st.apply_shortcut(text, &key_lower, is_shift, false, false, clip_text.as_deref()),
        );
        if key_lower == "a" {
            self.selected_all = !buf.is_empty();
        } else if out.handled {
            self.selected_all = false;
        }
        if let Some(clip) = out.write_clipboard {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(clip));
        }
        if out.mutated {
            self.ime.clear_ime_state();
            self.apply_query_text(buf, cx);
        } else if out.handled {
            crate::components::ui::notify_caret_activity();
            cx.notify();
        }
        out.handled
    }

    fn try_unified_non_char(
        &mut self,
        key: &str,
        is_shift: bool,
        is_alt: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let key_lower = key.to_ascii_lowercase();
        if !matches!(
            key_lower.as_str(),
            "backspace" | "delete" | "left" | "right" | "home" | "end"
        ) {
            return false;
        }
        let mut buf = self.state.query.clone();
        if self.selected_all {
            crate::components::ui::unified_input_select_all(
                cx,
                ImeAnchorKey::GlobalSearchModal,
                &buf,
            );
            self.selected_all = false;
        }
        let out = crate::components::ui::unified_input_edit(
            cx,
            ImeAnchorKey::GlobalSearchModal,
            &mut buf,
            |st, text| st.apply_non_char_key(text, &key_lower, is_shift, is_alt, false),
        );
        if out.handled {
            if out.mutated {
                self.apply_query_text(buf, cx);
            } else {
                crate::components::ui::notify_caret_activity();
                cx.notify();
            }
            return true;
        }
        false
    }

    pub fn insert_committed_text(&mut self, raw: &str, cx: &mut Context<Self>) {
        let clean = sanitize_paste_text(raw, false);
        if clean.is_empty() {
            return;
        }
        let mut buf = self.state.query.clone();
        if self.selected_all {
            crate::components::ui::unified_input_select_all(
                cx,
                ImeAnchorKey::GlobalSearchModal,
                &buf,
            );
            self.selected_all = false;
        }
        let mutated = crate::components::ui::unified_input_edit(
            cx,
            ImeAnchorKey::GlobalSearchModal,
            &mut buf,
            |st, text| st.insert_text(text, &clean),
        );
        if mutated {
            self.apply_query_text(buf, cx);
        }
    }

    pub fn handle_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        self.sync_tab_to_unified_scope();
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let cmd = mods.platform || mods.control;

        if key.eq_ignore_ascii_case("escape")
            || (cmd && !mods.shift && !mods.alt && key.eq_ignore_ascii_case("k"))
        {
            cx.stop_propagation();
            self.request_close(cx);
            return;
        }
        if key.eq_ignore_ascii_case("up") && !cmd {
            cx.stop_propagation();
            self.selected_all = false;
            self.unified.select_prev();
            self.state.selected_index = self.unified.selected_index;
            cx.notify();
            return;
        }
        if key.eq_ignore_ascii_case("down") && !cmd {
            cx.stop_propagation();
            self.selected_all = false;
            self.unified.select_next();
            self.state.selected_index = self.unified.selected_index;
            cx.notify();
            return;
        }
        if key.eq_ignore_ascii_case("tab") {
            cx.stop_propagation();
            self.selected_all = false;
            let next_scope = if mods.shift {
                self.unified.scope.prev()
            } else {
                self.unified.scope.next()
            };
            self.set_scope(next_scope);
            cx.notify();
            return;
        }
        if key.eq_ignore_ascii_case("enter") {
            cx.stop_propagation();
            if self.ime.has_preedit() {
                if let Some(p) = self.ime.ime_preedit.take().filter(|s| !s.is_empty()) {
                    self.insert_committed_text(&p, cx);
                }
                return;
            }
            self.activate_selected_unified(cx);
            return;
        }
        if cmd && !mods.alt {
            if !mods.shift && key.len() == 1 {
                if let Some(ch) = key.chars().next() {
                    if ('1'..='9').contains(&ch) {
                        cx.stop_propagation();
                        let digit = (ch as u8 - b'0') as usize;
                        self.activate_shortcut_digit(digit, cx);
                        return;
                    }
                }
            }
            if self.try_unified_shortcut(key, mods.shift, cx) {
                cx.stop_propagation();
                return;
            }
        }
        if key.eq_ignore_ascii_case("backspace") && self.ime.has_preedit() {
            cx.stop_propagation();
            self.ime.clear_preedit();
            cx.notify();
            return;
        }
        if !cmd && self.try_unified_non_char(key, mods.shift, mods.alt, cx) {
            cx.stop_propagation();
            return;
        }
        if !cmd && !mods.alt {
            if self.ime.has_preedit() || self.ime.take_just_committed() {
                return;
            }
            if key == "space" {
                cx.stop_propagation();
                self.insert_committed_text(" ", cx);
            } else if let Some(ref kc) = event.keystroke.key_char {
                if !kc.chars().all(|c| c.is_control()) {
                    cx.stop_propagation();
                    self.insert_committed_text(kc, cx);
                }
            }
        }
    }

    /// Window-level key-down handler wired to `.on_key_down` that leaves printable characters
    /// and active CJK IME composition keys unstopped so GPUI's `NSTextInputClient` / Linux IME
    /// routes input cleanly into `EntityInputHandler`.
    pub fn handle_window_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        self.sync_tab_to_unified_scope();
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let cmd = mods.platform || mods.control;

        if cmd && !mods.alt {
            if !mods.shift && key.eq_ignore_ascii_case("k") {
                cx.stop_propagation();
                self.request_close(cx);
                return;
            }
            if !mods.shift && key.len() == 1 {
                if let Some(ch) = key.chars().next() {
                    if ('1'..='9').contains(&ch) {
                        cx.stop_propagation();
                        let digit = (ch as u8 - b'0') as usize;
                        self.activate_shortcut_digit(digit, cx);
                        return;
                    }
                }
            }
            if self.try_unified_shortcut(key, mods.shift, cx) {
                cx.stop_propagation();
                return;
            }
        }

        // While the OS IME is composing preedit text (e.g., Chinese Pinyin candidates),
        // never stop propagation on navigation, Escape, Backspace, Enter, Space, or letters.
        if self.ime.has_preedit() {
            return;
        }

        if key.eq_ignore_ascii_case("escape") {
            cx.stop_propagation();
            self.request_close(cx);
            return;
        }
        if key.eq_ignore_ascii_case("up") {
            cx.stop_propagation();
            self.selected_all = false;
            self.unified.select_prev();
            self.state.selected_index = self.unified.selected_index;
            cx.notify();
            return;
        }
        if key.eq_ignore_ascii_case("down") {
            cx.stop_propagation();
            self.selected_all = false;
            self.unified.select_next();
            self.state.selected_index = self.unified.selected_index;
            cx.notify();
            return;
        }
        if key.eq_ignore_ascii_case("tab") {
            cx.stop_propagation();
            self.selected_all = false;
            let next_scope = if mods.shift {
                self.unified.scope.prev()
            } else {
                self.unified.scope.next()
            };
            self.set_scope(next_scope);
            cx.notify();
            return;
        }
        if key.eq_ignore_ascii_case("enter") {
            cx.stop_propagation();
            self.activate_selected_unified(cx);
            return;
        }
        if !cmd && self.try_unified_non_char(key, mods.shift, mods.alt, cx) {
            cx.stop_propagation();
            return;
        }
        // Printable keys and space are intentionally NOT stopped so OS IME / EntityInputHandler handles them.
    }
}

impl EntityInputHandler for GlobalSearchModal {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let full = crate::components::ui::unified_input_combined_text(
            cx,
            ImeAnchorKey::GlobalSearchModal,
            &self.state.query,
            self.ime.ime_preedit.as_deref(),
        );
        let start = utf16_offset_to_utf8(&full, range_utf16.start);
        let end = utf16_offset_to_utf8(&full, range_utf16.end).max(start);
        Some(full.get(start..end).unwrap_or("").to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(crate::components::ui::unified_input_utf16_selection(
            cx,
            ImeAnchorKey::GlobalSearchModal,
            &self.state.query,
            self.ime.ime_preedit.as_deref(),
        ))
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        crate::components::ui::unified_input_marked_utf16_range(
            cx,
            ImeAnchorKey::GlobalSearchModal,
            &self.state.query,
            self.ime.ime_preedit.as_deref(),
        )
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.ime.ime_preedit.take().filter(|s| !s.is_empty()) {
            self.insert_committed_text(&p, cx);
            self.ime.mark_ime_committed();
            return;
        }
        self.ime.clear_ime_state();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_composing = self.ime.has_preedit();
        let pre_before = self.ime.ime_preedit.clone();
        self.ime.clear_ime_state();
        let clean = sanitize_paste_text(text, false);
        let mut buf = self.state.query.clone();
        if self.selected_all {
            crate::components::ui::unified_input_select_all(
                cx,
                ImeAnchorKey::GlobalSearchModal,
                &buf,
            );
            self.selected_all = false;
        }
        let mutated = crate::components::ui::unified_input_edit(
            cx,
            ImeAnchorKey::GlobalSearchModal,
            &mut buf,
            |st, dst| st.apply_ime_replace(dst, range_utf16, &clean, pre_before.as_deref(), false),
        );
        if mutated {
            self.apply_query_text(buf, cx);
            if was_composing && !clean.is_empty() {
                self.ime.mark_ime_committed();
            }
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::components::ui::notify_caret_activity();
        if new_text.is_empty() {
            self.ime.clear_ime_state();
            let total_chars = self.state.query.chars().count();
            self.state
                .set_caret_x((total_chars as f64) * 8.0, now_wall_ms());
            cx.notify();
            return;
        }
        if let Some(committed) = self.ime.handle_replace_and_mark(new_text) {
            self.insert_committed_text(&committed, cx);
            self.ime.mark_ime_committed();
        } else {
            let total_chars = self.state.query.chars().count()
                + self
                    .ime
                    .ime_preedit
                    .as_deref()
                    .map_or(0, |p| p.chars().count());
            self.state
                .set_caret_x((total_chars as f64) * 8.0, now_wall_ms());
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let container =
            crate::components::ui::effective_ime_container_bounds(element_bounds, window);
        let chars = self.state.query.chars().count()
            + self
                .ime
                .ime_preedit
                .as_deref()
                .map_or(0, |p| p.chars().count());
        let caret_x = container.origin.x + px(42.0 + (chars as f32 * 8.0).min(240.0));
        let fallback = Bounds::new(
            point(caret_x, container.origin.y + px(14.0)),
            size(px(2.0), px(20.0)),
        );
        Some(crate::components::ui::resolve_ime_bounds_for_window(
            window,
            crate::components::ui::ImeAnchorKey::GlobalSearchModal,
            self.ime.has_preedit(),
            fallback,
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(utf16_len(&self.state.query) + self.ime.ime_preedit.as_deref().map_or(0, utf16_len))
    }
}

fn render_highlighted_text(
    text: &str,
    query: &str,
    base_color: Rgba,
    match_color: Rgba,
    font_size: f32,
    base_weight: FontWeight,
) -> AnyElement {
    let (pre, hit, post) = split_highlight_segments(text, query);
    if hit.is_empty() {
        return div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_size(px(font_size))
            .font_weight(base_weight)
            .text_color(base_color)
            .child(text.to_string())
            .into_any_element();
    }
    div()
        .flex_1()
        .min_w(px(0.0))
        .overflow_hidden()
        .whitespace_nowrap()
        .flex()
        .items_center()
        .text_size(px(font_size))
        .when(!pre.is_empty(), |el| {
            el.child(
                div()
                    .font_weight(base_weight)
                    .text_color(base_color)
                    .child(pre),
            )
        })
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(match_color)
                .child(hit),
        )
        .when(!post.is_empty(), |el| {
            el.child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_weight(base_weight)
                    .text_color(base_color)
                    .child(post),
            )
        })
        .into_any_element()
}

fn render_result_leading_visual(
    item: &GlobalSearchResultItem,
    text_muted: Rgba,
    is_dark: bool,
) -> AnyElement {
    match item.section {
        GlobalSearchSectionKind::Agents | GlobalSearchSectionKind::Messages => {
            if let Some(raw) = item.avatar_seed.as_deref() {
                if let Some(rest) = raw.strip_prefix("botavatar|") {
                    let mut parts = rest.splitn(3, '|');
                    let seed = parts.next().unwrap_or(item.id.as_str());
                    let shape = parts.next().filter(|s| !s.trim().is_empty());
                    let color = parts.next().filter(|s| !s.trim().is_empty());
                    return render_canonical_bot_avatar(
                        seed,
                        shape,
                        color,
                        20.0,
                        AvatarMood::Idle,
                        None,
                        is_dark,
                    )
                    .into_any_element();
                }
            }
            let seed = item.avatar_seed.as_deref().unwrap_or(item.id.as_str());
            render_plush_bot_avatar(seed, None, None, None, 20.0, AvatarMood::Idle, None)
                .into_any_element()
        }
        GlobalSearchSectionKind::Channels => div()
            .w(px(20.0))
            .h(px(20.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(14.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(text_muted)
            .child("#")
            .into_any_element(),
        GlobalSearchSectionKind::Files => div()
            .w(px(20.0))
            .h(px(20.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(tg_icon_rgba(IconName::FileDoc, 15.0, text_muted))
            .into_any_element(),
        GlobalSearchSectionKind::Routines => div()
            .w(px(20.0))
            .h(px(20.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(tg_icon_rgba(IconName::ClockSending, 15.0, text_muted))
            .into_any_element(),
        GlobalSearchSectionKind::Actions => div()
            .w(px(20.0))
            .h(px(20.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(tg_icon_rgba(IconName::ComposePen, 14.0, text_muted))
            .into_any_element(),
        GlobalSearchSectionKind::Settings => div()
            .w(px(20.0))
            .h(px(20.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(tg_icon_rgba(IconName::SettingsGear, 15.0, text_muted))
            .into_any_element(),
    }
}

impl Render for GlobalSearchModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_tab_to_unified_scope();
        let ob = self.palette.openbot_palette();
        let is_dark = self.palette.mode.is_dark();
        let lang = self.language_id.clone();
        let vp = window.viewport_size();
        let vp_w = f32::from(vp.width);
        let vp_h = f32::from(vp.height);
        let modal_layout = crate::views::openbot::agent_studio::compute_global_search_modal_layout(
            vp_w, vp_h, is_dark,
        );
        let (large_w, large_h) = self.unified.modal_dimensions();
        let card_w = (large_w as f32).min((vp_w - 48.0).max(320.0));
        let top_offset = modal_layout.top_px.min(84.0);
        let list_max_h = ((large_h as f32) - 140.0).min(modal_layout.list_max_h_px.max(360.0));
        let card_bg = rgb(self.palette.card_bg);
        let ring = ob
            .rgba("--openbot-dialog-ring")
            .unwrap_or_else(|| ob.border_strong_hairline());
        let divider = ob.border();
        let hover_bg = ob.hover();
        let active_bg = ob.bg_control_active();
        let kbd_bg = ob.bg_control_hover();
        let text_pri = ob.text_primary();
        let text_sec = ob.text_secondary();
        let text_muted = ob.text_muted();

        let fh = self.focus_handle.clone();
        let view = cx.entity().clone();
        let ime_canvas = canvas(
            |bounds, _, _| bounds,
            move |bounds, _, window, cx| {
                window.handle_input(&fh, ElementInputHandler::new(bounds, view.clone()), cx);
            },
        )
        .absolute()
        .inset_0()
        .size_full();

        let query_snapshot = self.state.query.clone();
        let preedit_snapshot = self.ime.ime_preedit.clone().unwrap_or_default();
        let active_scope = self.unified.scope;
        let selected_idx = self.unified.selected_index;
        let now_ms = now_wall_ms() as f64;

        let scope_strip = div()
            .w_full()
            .px(px(12.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(divider)
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .children(PaletteScope::ALL.into_iter().map(|scope| {
                let active = scope == active_scope;
                div()
                    .id(("global-search-unified-scope", scope as usize))
                    .cursor_pointer()
                    .px(px(9.0))
                    .py(px(4.0))
                    .rounded_full()
                    .bg(if active {
                        ob.surface_light()
                    } else {
                        ob.bg_control()
                    })
                    .text_size(px(11.5))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active { ob.text_on_light() } else { text_sec })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.set_scope(scope);
                            cx.notify();
                        }),
                    )
                    .child(scope.label(&lang))
            }));

        let mut list_body = div()
            .id("global-search-results-scroll")
            .flex_1()
            .min_h(px(0.0))
            .max_h(px(list_max_h))
            .overflow_y_scroll()
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(2.0));

        let visible_matches: Vec<_> = self.unified.results.iter().take(24).cloned().collect();
        for (row_idx, matched) in visible_matches.iter().enumerate() {
            let selected = row_idx == selected_idx;
            let resolved_item = self
                .unified
                .resolve_global_search_item_for_entry(&matched.entry);
            let leading = render_result_leading_visual(&resolved_item, text_muted, is_dark);
            let snippet = snippet_around(&resolved_item.subtitle, &query_snapshot);
            let title_el = render_highlighted_text(
                &matched.entry.title,
                &query_snapshot,
                text_pri,
                text_pri,
                13.5,
                FontWeight::MEDIUM,
            );
            let subtitle_el = (!snippet.is_empty()).then(|| {
                render_highlighted_text(
                    &snippet,
                    &query_snapshot,
                    text_muted,
                    text_pri,
                    12.5,
                    FontWeight::NORMAL,
                )
            });
            let slash_alias = matched.entry.slash_alias.clone();
            let shortcut_hint = matched.entry.shortcut_hint.clone();
            let badge = resolved_item.badge.clone();
            let item_for_click = resolved_item;

            list_body = list_body.child(
                div()
                    .id(SharedString::from(format!("global-search-row-{row_idx}")))
                    .h(px(GLOBAL_SEARCH_RESULT_HEIGHT_PX))
                    .flex_shrink_0()
                    .w_full()
                    .px(px(8.0))
                    .rounded(px(7.0))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .when(selected, |el| el.bg(active_bg))
                    .hover(move |s| if selected { s } else { s.bg(hover_bg) })
                    .on_hover(cx.listener(move |this, hovered, _, cx| {
                        if *hovered && this.unified.selected_index != row_idx {
                            this.unified.selected_index = row_idx;
                            this.state.selected_index = row_idx;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.activate_item(item_for_click.clone(), cx);
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(leading)
                            .child(
                                div()
                                    .max_w(px(240.0))
                                    .min_w(px(0.0))
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .child(title_el),
                            )
                            .when_some(slash_alias, |el, alias| {
                                el.child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(px(5.0))
                                        .bg(ob.bg_control())
                                        .text_size(px(10.5))
                                        .text_color(text_muted)
                                        .child(alias),
                                )
                            })
                            .when_some(subtitle_el, |el, sub| el.child(sub)),
                    )
                    .when_some(badge, |el, b| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(12.0))
                                .text_color(text_muted)
                                .child(b),
                        )
                    })
                    .when_some(shortcut_hint, |el, hint| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(ob.bg_control())
                                .text_size(px(11.0))
                                .text_color(text_sec)
                                .child(hint),
                        )
                    })
                    .when(selected, |el| {
                        el.child(
                            div()
                                .h(px(20.0))
                                .px(px(5.0))
                                .rounded(px(4.0))
                                .bg(kbd_bg)
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.0))
                                .text_color(text_muted)
                                .child("↵"),
                        )
                    }),
            );
        }

        if let Some(remote_err) = self.state.remote_error.clone() {
            let danger = ob.danger();
            list_body = list_body.child(
                div()
                    .id("global-search-remote-error-banner")
                    .mx(px(12.0))
                    .my(px(6.0))
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(active_bg)
                    .border_1()
                    .border_color(danger)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(12.0))
                            .text_color(danger)
                            .child(remote_err),
                    )
                    .child(
                        div()
                            .id("global-search-remote-retry-btn")
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(kbd_bg)
                            .hover(move |s| s.bg(hover_bg))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_pri)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                let seq = this.state.retry_remote_search(now_wall_ms());
                                let q = if this.state.debounced_query.trim().is_empty() {
                                    this.state.query.clone()
                                } else {
                                    this.state.debounced_query.clone()
                                };
                                this.pending_remote_search = Some((seq, q));
                                cx.notify();
                            }))
                            .child(tr_str(&lang, "重试", "Retry")),
                    ),
            );
        }

        if visible_matches.is_empty() {
            let empty_plush = self
                .state
                .plush
                .render_element(now_ms, modal_layout.plush_size_px);
            list_body = list_body.child(
                div()
                    .min_h(px(148.0))
                    .py(px(12.0))
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .child(empty_plush)
                    .child(
                        div()
                            .text_size(px(14.0))
                            .text_color(text_muted)
                            .child(tr_str(&lang, "无匹配结果", "No results found")),
                    ),
            );
        }

        let kbd_chip = |label: &'static str| {
            div()
                .h(px(20.0))
                .px(px(5.0))
                .rounded(px(4.0))
                .bg(active_bg)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(text_sec)
                .child(label)
        };

        let input_display = crate::components::ui::render_single_line_input_text(
            crate::components::ui::SingleLineInputProps {
                text: &query_snapshot,
                preedit: (!preedit_snapshot.is_empty()).then_some(preedit_snapshot.as_str()),
                placeholder: tr_str(
                    &lang,
                    "搜索发布士会话、命令、文件、服务商与账单...",
                    "Search Fabushi sessions, commands, files, providers, billing...",
                ),
                focused: true,
                masked: false,
                selected_all: self.selected_all,
                font_size_px: 14.5,
                text_color: text_pri,
                placeholder_color: text_muted,
                caret_color: text_pri,
                preedit_color: text_sec,
                preedit_underline_color: text_pri,
                selection_bg: ob.accent_soft(),
                anchor_key: crate::components::ui::ImeAnchorKey::GlobalSearchModal,
            },
        );

        div()
            .id("global-search-backdrop")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.handle_window_key_down(event, cx);
            }))
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x00000047))
            .flex()
            .justify_center()
            .items_start()
            .pt(px(top_offset))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.request_close(cx);
                }),
            )
            .child(
                div()
                    .id("global-search-dialog-card")
                    .relative()
                    .w(px(card_w))
                    .rounded(px(14.0))
                    .bg(card_bg)
                    .border_1()
                    .border_color(ring)
                    .shadow(self.palette.popover_shadows())
                    .overflow_hidden()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| cx.stop_propagation()),
                    )
                    .flex()
                    .flex_col()
                    .child(ime_canvas)
                    .child(
                        div()
                            .h(px(modal_layout.input_height_px))
                            .flex_shrink_0()
                            .w_full()
                            .pl(px(14.0))
                            .pr(px(12.0))
                            .border_b_1()
                            .border_color(divider)
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(tg_icon_rgba(IconName::Search, 16.0, text_muted))
                            .child(input_display),
                    )
                    .child(scope_strip)
                    .child(list_body)
                    .child(
                        div()
                            .h(px(modal_layout.footer_height_px))
                            .flex_shrink_0()
                            .w_full()
                            .px(px(16.0))
                            .border_t_1()
                            .border_color(divider)
                            .flex()
                            .items_center()
                            .gap(px(16.0))
                            .text_size(px(13.0))
                            .text_color(text_muted)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(kbd_chip("↑"))
                                    .child(kbd_chip("↓"))
                                    .child(tr_str(&lang, "导航", "Navigate")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(kbd_chip("↵"))
                                    .child(tr_str(&lang, "打开", "Open")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(kbd_chip("Tab"))
                                    .child(tr_str(&lang, "筛选", "Scope")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(kbd_chip("Esc"))
                                    .child(tr_str(&lang, "关闭", "Close")),
                            ),
                    ),
            )
    }
}
