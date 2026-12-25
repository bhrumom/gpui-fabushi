//! Anchored frosted-glass **Floating Ask & Streaming Chat Popover Window** for
//! **Fabushi Point and Chat (指向提问)**.
//!
//! Renders as a draggable `WindowKind::PopUp` (`WindowBackgroundAppearance::Blurred`) adapting
//! live to [`TdesktopThemePalette`] (`Light` / `Dark`), with full CJK/IME support via
//! [`TextInputController`] + [`EntityInputHandler`], reactive `tokio::sync::Notify` updates,
//! outside-click auto-dismiss (guarded against pinned / streaming / approval / draft states),
//! and auto-expanding height as conversation turns stream in.

use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use fabushi_ui_specs::point_and_chat::{
    PointAndChatMode, DEFAULT_QUICK_ACTIONS, POPOVER_DEFAULT_WIDTH_PX, POPOVER_MAX_HEIGHT_PX,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use parking_lot::RwLock;

use crate::components::ui::{
    effective_ime_container_bounds, notify_caret_activity, render_unified_multiline_input,
    resolve_ime_bounds_for_window, sanitize_paste_text, utf16_len, utf16_offset_to_utf8,
    ImeAnchorKey, TextInputController,
};
use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;

use super::shared_state::{PointAndChatAction, PointAndChatSharedState};

const BLUR_DISMISS_GRACE_MS: u64 = 350;
const COPY_FEEDBACK_MS: u64 = 1800;

/// Anchored floating Ask & Streaming Chat popover view.
pub struct PointPopoverView {
    pub(super) shared: Arc<RwLock<PointAndChatSharedState>>,
    pub(super) action_tx: tokio::sync::mpsc::UnboundedSender<PointAndChatAction>,
    pub(super) focus_handle: FocusHandle,
    pub(super) chat_scroll_handle: ScrollHandle,
    pub(super) input_text: String,
    pub(super) selected_all: bool,
    pub(super) ime: TextInputController,
    pub(super) bot_dropdown_open: bool,
    pub(super) expanded_attachment_id: Option<String>,
    pub(super) ax_banner_dismissed: bool,
    pub(super) copied_feedback_key: Option<String>,
    pub(super) copied_feedback_gen: u64,
    pub(super) last_seen_version: u64,
    pub(super) last_turn_fingerprint: (usize, usize),
    pub(super) last_auto_target_height: f32,
    pub(super) opened_at: Instant,
    pub(super) dismissed: bool,
    pub(super) did_initial_focus: bool,
    _wake_task: Task<()>,
    _activation_sub: Subscription,
}

impl PointPopoverView {
    pub fn new(
        shared: Arc<RwLock<PointAndChatSharedState>>,
        action_tx: tokio::sync::mpsc::UnboundedSender<PointAndChatAction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_version = shared.read().version;
        let wake_notify = Arc::clone(&shared.read().wake_notify);
        let shared_watch = Arc::clone(&shared);
        let mut seen_version = initial_version;

        let wake_task = cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                let notified = wake_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if shared_watch.read().version == seen_version {
                    notified.await;
                }
                seen_version = shared_watch.read().version;
                let keep = weak
                    .update(app, |this, cx| {
                        this.last_seen_version = seen_version;
                        let fp = {
                            let guard = this.shared.read();
                            (guard.turns.len(), guard.turns.last().map_or(0, |t| t.text.len()))
                        };
                        if fp != this.last_turn_fingerprint {
                            this.last_turn_fingerprint = fp;
                            this.chat_scroll_handle.scroll_to_bottom();
                        }
                        cx.notify();
                        !this.dismissed
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        });

        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active()
                || this.dismissed
                || this.opened_at.elapsed() < Duration::from_millis(BLUR_DISMISS_GRACE_MS)
            {
                return;
            }
            let has_unsent = !this.input_text.trim().is_empty() || this.ime.has_preedit();
            if this.shared.read().can_auto_dismiss_on_blur(has_unsent) {
                this.dismiss(window, cx);
            }
        });

        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle);

        Self {
            shared,
            action_tx,
            focus_handle,
            chat_scroll_handle: ScrollHandle::new(),
            input_text: String::new(),
            selected_all: false,
            ime: TextInputController::new(),
            bot_dropdown_open: false,
            expanded_attachment_id: None,
            ax_banner_dismissed: false,
            copied_feedback_key: None,
            copied_feedback_gen: 0,
            last_seen_version: initial_version,
            last_turn_fingerprint: (0, 0),
            last_auto_target_height: 0.0,
            opened_at: Instant::now(),
            dismissed: false,
            did_initial_focus: false,
            _wake_task: wake_task,
            _activation_sub: activation_sub,
        }
    }

    pub(super) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dismissed {
            return;
        }
        self.dismissed = true;
        self.bot_dropdown_open = false;
        let _ = self.action_tx.send(PointAndChatAction::DismissPopover);
        window.remove_window();
        cx.notify();
    }

    pub(super) fn copy_with_feedback(
        &mut self,
        key: String,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied_feedback_gen = self.copied_feedback_gen.wrapping_add(1);
        let feedback_gen = self.copied_feedback_gen;
        self.copied_feedback_key = Some(key);
        cx.notify();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            app.background_executor()
                .timer(Duration::from_millis(COPY_FEEDBACK_MS))
                .await;
            let _ = weak.update(app, |this, cx| {
                if this.copied_feedback_gen == feedback_gen {
                    this.copied_feedback_key = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn submit_prompt_text(&mut self, raw_prompt: String, cx: &mut Context<Self>) {
        let prompt = raw_prompt.trim().to_string();
        if prompt.is_empty() {
            return;
        }
        let bot_user_id = self.shared.read().selected_bot().map(|b| b.user_id);
        self.bot_dropdown_open = false;
        self.expanded_attachment_id = None;
        self.selected_all = false;
        self.ime.clear_ime_state();
        let _ = self.action_tx.send(PointAndChatAction::SubmitPrompt {
            prompt,
            bot_user_id,
        });
        self.chat_scroll_handle.scroll_to_bottom();
        cx.notify();
    }

    fn submit_current_input(&mut self, cx: &mut Context<Self>) {
        if self.shared.read().is_streaming() {
            return;
        }
        let prompt = std::mem::take(&mut self.input_text);
        if prompt.trim().is_empty() {
            self.input_text = prompt;
            return;
        }
        self.submit_prompt_text(prompt, cx);
    }

    fn cycle_bot(&mut self, reverse: bool, cx: &mut Context<Self>) {
        let next_id = {
            let guard = self.shared.read();
            if guard.available_bots.len() <= 1 {
                return;
            }
            let current_id = guard.selected_bot().map(|b| b.user_id);
            let idx = current_id
                .and_then(|id| guard.available_bots.iter().position(|b| b.user_id == id))
                .unwrap_or(0);
            let len = guard.available_bots.len();
            let next_idx = if reverse { (idx + len - 1) % len } else { (idx + 1) % len };
            guard.available_bots[next_idx].user_id
        };
        self.shared.write().selected_bot_user_id = Some(next_id);
        let _ = self.action_tx.send(PointAndChatAction::SelectBot { bot_user_id: next_id });
        cx.notify();
    }

    fn insert_committed_text(&mut self, raw: &str, cx: &mut Context<Self>) {
        let clean = sanitize_paste_text(raw, true);
        if clean.is_empty() {
            return;
        }
        self.ime.clear_preedit();
        if self.selected_all {
            crate::components::ui::unified_input_select_all(
                cx,
                ImeAnchorKey::PointAndChat,
                &self.input_text,
            );
            self.selected_all = false;
        }
        let mutated = crate::components::ui::unified_input_edit(
            cx,
            ImeAnchorKey::PointAndChat,
            &mut self.input_text,
            |st, text| st.insert_text(text, &clean),
        );
        if mutated {
            notify_caret_activity();
            cx.notify();
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let key_lower = key.to_ascii_lowercase();
        let mods = event.keystroke.modifiers;
        let cmd = mods.platform || mods.control;

        if cmd && !mods.alt {
            if matches!(
                key_lower.as_str(),
                "a" | "c" | "x" | "v" | "z" | "y" | "left" | "right" | "up" | "down" | "backspace" | "delete"
            ) {
                let clip_text = if key_lower == "v" {
                    cx.read_from_clipboard().and_then(|c| c.text())
                } else {
                    None
                };
                if self.selected_all && key_lower != "a" {
                    crate::components::ui::unified_input_select_all(
                        cx,
                        ImeAnchorKey::PointAndChat,
                        &self.input_text,
                    );
                }
                let out = crate::components::ui::unified_input_edit(
                    cx,
                    ImeAnchorKey::PointAndChat,
                    &mut self.input_text,
                    |st, text| {
                        st.apply_shortcut(
                            text,
                            &key_lower,
                            mods.shift,
                            false,
                            true,
                            clip_text.as_deref(),
                        )
                    },
                );
                if key_lower == "a" {
                    self.selected_all = !self.input_text.is_empty();
                } else if out.handled {
                    self.selected_all = false;
                }
                if let Some(clip) = out.write_clipboard {
                    cx.write_to_clipboard(ClipboardItem::new_string(clip));
                }
                if out.mutated {
                    self.ime.clear_ime_state();
                }
                if out.handled || matches!(key_lower.as_str(), "a" | "c" | "x" | "v") {
                    cx.stop_propagation();
                    notify_caret_activity();
                    cx.notify();
                    return;
                }
            }
        }

        // Never intercept keys while OS IME is composing preedit text
        if self.ime.has_preedit() {
            return;
        }

        if key_lower == "escape" {
            cx.stop_propagation();
            if self.bot_dropdown_open {
                self.bot_dropdown_open = false;
                cx.notify();
            } else if self.expanded_attachment_id.is_some() {
                self.expanded_attachment_id = None;
                cx.notify();
            } else if self.shared.read().is_streaming() {
                let _ = self.action_tx.send(PointAndChatAction::StopStreaming);
                cx.notify();
            } else {
                self.dismiss(window, cx);
            }
            return;
        }

        if key_lower == "tab" && !cmd {
            cx.stop_propagation();
            self.cycle_bot(mods.shift, cx);
            return;
        }

        if key_lower == "enter" || key_lower == "return" {
            if self.ime.take_just_committed() {
                return;
            }
            cx.stop_propagation();
            if mods.shift {
                self.insert_committed_text("\n", cx);
            } else {
                self.submit_current_input(cx);
                crate::components::ui::unified_input_force_reset(cx, ImeAnchorKey::PointAndChat);
            }
            return;
        }

        if !cmd
            && matches!(
                key_lower.as_str(),
                "backspace" | "delete" | "left" | "right" | "up" | "down" | "home" | "end"
            )
        {
            if self.selected_all {
                crate::components::ui::unified_input_select_all(
                    cx,
                    ImeAnchorKey::PointAndChat,
                    &self.input_text,
                );
                self.selected_all = false;
            }
            let out = crate::components::ui::unified_input_edit(
                cx,
                ImeAnchorKey::PointAndChat,
                &mut self.input_text,
                |st, text| {
                    st.apply_non_char_key(text, &key_lower, mods.shift, mods.alt, true)
                },
            );
            if out.handled {
                cx.stop_propagation();
                notify_caret_activity();
                cx.notify();
            }
        }
    }

    fn compute_desired_height(&self, snap: &PointAndChatSharedState) -> f32 {
        let mut h = 148.0f32;
        if !snap.attachments.is_empty() || snap.mode == PointAndChatMode::Capturing {
            h += 48.0;
        }
        if self.expanded_attachment_id.is_some() {
            h += 166.0;
        }
        if self.bot_dropdown_open {
            h += (snap.available_bots.len().clamp(1, 5) as f32) * 38.0 + 18.0;
        }
        if snap.mode == PointAndChatMode::PermissionRequired
            || !snap.screen_recording_granted
            || snap.mode == PointAndChatMode::Error
        {
            h += 112.0;
        } else if cfg!(target_os = "macos")
            && !snap.accessibility_granted
            && !self.ax_banner_dismissed
        {
            h += 34.0;
        }
        if snap.turns.is_empty() && snap.mode != PointAndChatMode::PermissionRequired {
            h += 34.0;
        } else if !snap.turns.is_empty() || snap.is_streaming() || snap.pending_approval.is_some() {
            let chars: usize = snap.turns.iter().map(|t| t.text.chars().count()).sum();
            h += ((snap.turns.len() as f32) * 58.0 + (chars as f32) * 0.42).clamp(124.0, 324.0);
            if snap.pending_approval.is_some() {
                h += 96.0;
            }
        }
        let extra_lines = self.input_text.lines().count().saturating_sub(1).min(3) as f32;
        (h + extra_lines * 18.0).clamp(160.0, POPOVER_MAX_HEIGHT_PX)
    }

    fn sync_auto_window_height(&mut self, snap: &PointAndChatSharedState, window: &mut Window) {
        let target_h = self.compute_desired_height(snap);
        if (target_h - self.last_auto_target_height).abs() < 14.0 {
            return;
        }
        let vp = window.viewport_size();
        let curr_w = f32::from(vp.width).max(POPOVER_DEFAULT_WIDTH_PX);
        let curr_h = f32::from(vp.height);
        self.last_auto_target_height = target_h;
        if target_h > curr_h + 8.0 || (target_h + 24.0 < curr_h && snap.turns.is_empty()) {
            window.resize(size(px(curr_w), px(target_h)));
        }
    }

    fn render_composer_section(
        &mut self,
        snap: &PointAndChatSharedState,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = &snap.palette;
        let is_streaming = snap.is_streaming();
        let can_send = !is_streaming && !self.input_text.trim().is_empty();
        let border_col = pal.hairline_border_rgba();
        let text_sec = rgb(pal.text_secondary);
        let input_bg = TdesktopThemePalette::rgba_with_alpha(
            pal.input_bg,
            if pal.mode.is_dark() { 0.86 } else { 0.94 },
        );
        let placeholder = tr_str(lang, "问 Fabushi 关于这里的内容…", "Ask Fabushi about this…");

        let fh = self.focus_handle.clone();
        let view = cx.entity().clone();
        let ime_canvas = canvas(
            |bounds, _, _| bounds,
            move |bounds, _, window, cx| {
                window.handle_input(&fh, ElementInputHandler::new(bounds, view.clone()), cx);
            },
        )
        .absolute().inset_0().size_full();

        let quick_chips_row = if snap.turns.is_empty()
            && snap.mode != PointAndChatMode::PermissionRequired
        {
            let mut row = div().w_full().flex().flex_wrap().items_center().gap(px(5.0));
            for chip in DEFAULT_QUICK_ACTIONS {
                let label = if snap.is_zh { chip.label_zh } else { chip.label_en };
                let prompt = if snap.is_zh { chip.prompt_zh } else { chip.prompt_en };
                row = row.child(
                    div()
                        .id(SharedString::from(format!("pt-quick-chip-{}", chip.id)))
                        .cursor_pointer().px(px(8.5)).py(px(3.5)).rounded_full()
                        .bg(pal.row_hover_rgba()).border_1().border_color(border_col)
                        .hover(|s| s.bg(pal.row_active_rgba()))
                        .text_size(px(11.0)).font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(pal.text_primary))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.submit_prompt_text(prompt.to_string(), cx);
                        }))
                        .child(label),
                );
            }
            Some(row)
        } else {
            None
        };

        let send_btn = if is_streaming {
            div()
                .id("pt-composer-stop-btn")
                .cursor_pointer().w(px(28.0)).h(px(28.0)).flex_shrink_0().rounded_full()
                .bg(rgb(pal.danger)).hover(|s| s.opacity(0.88))
                .flex().items_center().justify_center()
                .text_size(px(10.0)).font_weight(FontWeight::BOLD).text_color(rgb(0xFFFFFF))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    let _ = this.action_tx.send(PointAndChatAction::StopStreaming);
                    cx.notify();
                }))
                .child("■")
                .into_any_element()
        } else {
            div()
                .id("pt-composer-send-btn")
                .cursor_pointer().w(px(28.0)).h(px(28.0)).flex_shrink_0().rounded_full()
                .bg(if can_send { rgb(pal.accent) } else { pal.row_active_rgba() })
                .when(can_send, |b| b.hover(|s| s.opacity(0.9)))
                .flex().items_center().justify_center()
                .text_size(px(13.0)).font_weight(FontWeight::BOLD)
                .text_color(if can_send { rgb(0xFFFFFF) } else { text_sec })
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.submit_current_input(cx);
                    crate::components::ui::unified_input_force_reset(cx, ImeAnchorKey::PointAndChat);
                }))
                .child("↑")
                .into_any_element()
        };

        let input_rendered = render_unified_multiline_input(
            &self.input_text,
            self.ime.ime_preedit.as_deref(),
            placeholder,
            true,
            self.selected_all,
            13.0,
            ImeAnchorKey::PointAndChat,
            pal,
        );
        let footer_hints = tr_str(
            lang,
            "Enter 发送 · Shift+Enter 换行 · Tab 切换机器人 · Esc 关闭",
            "Enter send · Shift+Enter newline · Tab switch bot · Esc close",
        );

        div()
            .w_full().flex_shrink_0().px(px(12.0)).pt(px(8.0)).pb(px(10.0))
            .border_t_1().border_color(pal.separator_rgba())
            .flex().flex_col().gap(px(7.0))
            .when_some(quick_chips_row, |col, row| col.child(row))
            .child(
                div()
                    .id("pt-composer-input-box")
                    .relative().w_full().min_h(px(40.0)).max_h(px(96.0))
                    .px(px(10.0)).py(px(6.0)).rounded(px(11.0))
                    .bg(input_bg).border_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.55))
                    .cursor_text().flex().items_end().gap(px(8.0))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                        window.focus(&this.focus_handle);
                        this.selected_all = false;
                        notify_caret_activity();
                        cx.notify();
                    }))
                    .child(ime_canvas)
                    .child(
                        div()
                            .id("pt-composer-input-scroll")
                            .flex_1().min_w(px(0.0)).max_h(px(82.0)).py(px(3.0))
                            .overflow_y_scroll().child(input_rendered),
                    )
                    .child(send_btn),
            )
            .child(
                div()
                    .w_full().flex().items_center().justify_between().gap(px(8.0))
                    .child(div().truncate().text_size(px(10.0)).text_color(text_sec).child(footer_hints))
                    .when(!snap.hotkey_label.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_shrink_0().px(px(5.5)).py(px(1.5)).rounded(px(4.5))
                                .bg(pal.row_hover_rgba()).border_1().border_color(border_col)
                                .text_size(px(9.5)).font_weight(FontWeight::MEDIUM).text_color(text_sec)
                                .child(snap.hotkey_label.clone()),
                        )
                    }),
            )
            .into_any_element()
    }
}

impl Focusable for PointPopoverView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for PointPopoverView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let full = crate::components::ui::unified_input_combined_text(
            cx,
            ImeAnchorKey::PointAndChat,
            &self.input_text,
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
            ImeAnchorKey::PointAndChat,
            &self.input_text,
            self.ime.ime_preedit.as_deref(),
        ))
    }

    fn marked_text_range(&self, _window: &mut Window, cx: &mut Context<Self>) -> Option<Range<usize>> {
        crate::components::ui::unified_input_marked_utf16_range(
            cx,
            ImeAnchorKey::PointAndChat,
            &self.input_text,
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
        let clean = sanitize_paste_text(text, true);
        if self.selected_all {
            crate::components::ui::unified_input_select_all(
                cx,
                ImeAnchorKey::PointAndChat,
                &self.input_text,
            );
            self.selected_all = false;
        }
        let mutated = crate::components::ui::unified_input_edit(
            cx,
            ImeAnchorKey::PointAndChat,
            &mut self.input_text,
            |st, dst| st.apply_ime_replace(dst, range_utf16, &clean, pre_before.as_deref(), true),
        );
        if mutated {
            notify_caret_activity();
            if was_composing && !clean.is_empty() {
                self.ime.mark_ime_committed();
            }
            cx.notify();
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
        notify_caret_activity();
        if new_text.is_empty() {
            self.ime.clear_ime_state();
            cx.notify();
            return;
        }
        if let Some(committed) = self.ime.handle_replace_and_mark(new_text) {
            self.insert_committed_text(&committed, cx);
            self.ime.mark_ime_committed();
        } else {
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
        let container = effective_ime_container_bounds(element_bounds, window);
        let chars = self.input_text.chars().count()
            + self.ime.ime_preedit.as_deref().map_or(0, |p| p.chars().count());
        let caret_x = container.origin.x + px(14.0 + (chars as f32 * 7.5).min(280.0));
        let fallback = Bounds::new(point(caret_x, container.origin.y + px(12.0)), size(px(2.0), px(18.0)));
        Some(resolve_ime_bounds_for_window(
            window,
            ImeAnchorKey::PointAndChat,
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
        Some(utf16_len(&self.input_text) + self.ime.ime_preedit.as_deref().map_or(0, utf16_len))
    }
}

impl Render for PointPopoverView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::defer_drop_evicted_render_images(window);
        if !self.did_initial_focus {
            self.did_initial_focus = true;
            window.focus(&self.focus_handle);
        }

        let snap = self.shared.read().clone();
        self.sync_auto_window_height(&snap, window);

        let lang = if snap.is_zh { "zh-CN" } else { "en" };
        let pal = &snap.palette;
        let is_dark = pal.mode.is_dark();
        let surface_bg = TdesktopThemePalette::rgba_with_alpha(
            pal.card_bg,
            if is_dark { 0.90 } else { 0.93 },
        );
        let outer_border = if is_dark { rgba(0xFFFFFF22) } else { rgba(0x1C1C1C22) };

        let header = self.render_header(&snap, lang, cx);
        let dropdown = self.bot_dropdown_open.then(|| self.render_bot_dropdown(&snap, lang, cx));
        let context_strip = self.render_context_strip(&snap, lang, cx);
        let status_cards = self.render_status_cards(&snap, lang, cx);
        let chat_area = self.render_chat_area(&snap, lang, cx);
        let composer = self.render_composer_section(&snap, lang, cx);

        div()
            .id("fabushi-point-popover-root")
            .track_focus(&self.focus_handle)
            .size_full().relative().bg(surface_bg)
            .border_1().border_color(outer_border).rounded(px(14.0))
            .shadow(pal.popover_shadows()).overflow_hidden().flex().flex_col()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.handle_key_down(ev, window, cx);
            }))
            .child(header)
            .when_some(dropdown, |root, dd| root.child(dd))
            .when_some(context_strip, |root, strip| root.child(strip))
            .when_some(status_cards, |root, cards| root.child(cards))
            .when_some(chat_area, |root, chat| root.child(chat))
            .child(composer)
    }
}
