//! Fabushi Prompt Queue & Steer Strip (`OC-F33`).
//!
//! Backed directly by [`opencode_core::QueueMachine`] so every queued follow-up
//! (`Enter` = `Delivery::Queue`, `Alt+Enter` = `Delivery::QueueFirst`,
//! `Mod+Enter` = `Delivery::Steer`), inline edit during in-flight RPCs
//! (`QueueState::EditingWhileMutating`), ambiguous undo reconciliation
//! (`UNDO_DOUBT_SECS`), staged-revert guard (`QueueEffect::BlockedByRevert`),
//! and priority `WriteLane::Control` mutation dispatch stay deterministic and
//! race-free.

use gpui::prelude::FluentBuilder;
use gpui::*;
use opencode_core::{
    Attempt, Delivery, QueueEffect, QueueEvent, QueueMachine, QueueMutationOp, QueueState,
    QueuedPrompt, WriteLane, UNDO_DOUBT_SECS,
};

use crate::theme::TdesktopThemePalette;

/// Interactive actions emitted by [`PromptQueueBar`] controls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueBarAction {
    /// Start editing a queued prompt inline (works even during `QueueState::Mutating`,
    /// transitioning cleanly into `QueueState::EditingWhileMutating`).
    BeginEdit(String),
    /// Save the active inline edit (`QueueEvent::CommitEdit`).
    SaveEdit,
    /// Cancel inline editing and restore any stashed composer draft.
    CancelEdit,
    /// Request undo/removal of a queued prompt (`QueueEvent::Undo`, honoring `UNDO_DOUBT_SECS`).
    RequestUndo(String),
    /// Move queued prompt one slot earlier in delivery order.
    MoveUp(usize),
    /// Move queued prompt one slot later in delivery order.
    MoveDown(usize),
    /// Promote a queued prompt to `Delivery::QueueFirst` or `Delivery::Steer`.
    Promote(String, Delivery),
    /// Request unrevert / redo when staged revert blocks queue mutations.
    RequestUnrevertRedo,
}

/// Outbound queue mutation ready for transport on [`WriteLane::Control`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchedQueueMutation {
    pub attempt: Attempt,
    pub op: QueueMutationOp,
    pub lane: WriteLane,
}

/// Stateful GPUI view-model & renderer for the Fabushi Prompt Queue & Steer strip.
#[derive(Debug, Clone)]
pub struct PromptQueueBar {
    pub session_id: String,
    pub machine: QueueMachine,
    pub pending_mutations: Vec<DispatchedQueueMutation>,
    pub staged_revert_banner: Option<String>,
    pub undo_doubt_notice: Option<String>,
    pub last_error: Option<String>,
    pub pending_editor_load: Option<String>,
    pub pending_draft_restore: Option<String>,
    pub pending_unrevert_request: bool,
    next_seq: u64,
}

impl Default for PromptQueueBar {
    fn default() -> Self {
        Self::new()
    }
}

impl PromptQueueBar {
    pub fn new() -> Self {
        Self {
            session_id: "active".to_string(),
            machine: QueueMachine::new(),
            pending_mutations: Vec::new(),
            staged_revert_banner: None,
            undo_doubt_notice: None,
            last_error: None,
            pending_editor_load: None,
            pending_draft_restore: None,
            pending_unrevert_request: false,
            next_seq: 1,
        }
    }

    pub fn set_session_id(&mut self, session_id: impl Into<String>) {
        self.session_id = session_id.into();
    }

    /// Maps keyboard submit modifiers while an agent turn is running:
    /// - `Mod+Enter` (`Cmd+Enter` / `Ctrl+Enter`) -> [`Delivery::Steer`]
    /// - `Alt+Enter` -> [`Delivery::QueueFirst`]
    /// - `Enter` -> [`Delivery::Queue`]
    pub const fn delivery_for_submit_modifiers(alt: bool, mod_key: bool) -> Delivery {
        if mod_key {
            Delivery::Steer
        } else if alt {
            Delivery::QueueFirst
        } else {
            Delivery::Queue
        }
    }

    /// Human-readable delivery priority badge label.
    pub const fn delivery_badge_label(delivery: Delivery, is_zh: bool) -> &'static str {
        match (delivery, is_zh) {
            (Delivery::Steer, true) => "插队引导",
            (Delivery::Steer, false) => "STEER",
            (Delivery::QueueFirst, true) => "优先",
            (Delivery::QueueFirst, false) => "NEXT",
            (Delivery::Queue, true) => "队列",
            (Delivery::Queue, false) => "QUEUE",
        }
    }

    #[inline]
    pub fn items(&self) -> &[QueuedPrompt] {
        self.machine.items()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.machine.items().is_empty()
    }

    #[inline]
    pub fn is_reverted(&self) -> bool {
        self.machine.is_reverted()
    }

    #[inline]
    pub fn is_editing(&self) -> bool {
        matches!(
            self.machine.state(),
            QueueState::Editing { .. } | QueueState::EditingWhileMutating { .. }
        )
    }

    #[inline]
    pub fn is_editing_while_mutating(&self) -> bool {
        matches!(self.machine.state(), QueueState::EditingWhileMutating { .. })
    }

    #[inline]
    pub fn editing_prompt_id(&self) -> Option<&str> {
        match self.machine.state() {
            QueueState::Editing { prompt_id, .. }
            | QueueState::EditingWhileMutating { prompt_id, .. } => Some(prompt_id.as_str()),
            _ => None,
        }
    }

    #[inline]
    pub fn is_mutating(&self) -> bool {
        matches!(
            self.machine.state(),
            QueueState::Mutating { .. } | QueueState::EditingWhileMutating { .. }
        )
    }

    #[inline]
    pub fn is_in_undo_doubt(&self) -> bool {
        matches!(
            self.machine.state(),
            QueueState::Mutating {
                doubt_until_ms: Some(_),
                ..
            } | QueueState::EditingWhileMutating {
                doubt_until_ms: Some(_),
                ..
            }
        )
    }

    /// Returns `true` when the strip should be rendered above the composer.
    pub fn is_visible(&self) -> bool {
        !self.items().is_empty()
            || self.is_editing()
            || self.is_mutating()
            || self.staged_revert_banner.is_some()
            || self.undo_doubt_notice.is_some()
            || self.last_error.is_some()
    }

    /// Updates staged-revert lock status. While `reverted == true`, queue
    /// enqueue/edit/reorder/undo are blocked cleanly and the UI prompts redo.
    pub fn set_reverted(&mut self, reverted: bool) {
        let _ = self.apply_event(QueueEvent::SetReverted(reverted));
        if reverted {
            self.staged_revert_banner = Some(
                "Session is in staged revert — unrevert (redo) before editing or reordering queued prompts."
                    .to_string(),
            );
        } else {
            self.staged_revert_banner = None;
        }
    }

    /// Enqueues or steers a follow-up prompt on [`WriteLane::Control`].
    pub fn enqueue_prompt(
        &mut self,
        text: impl Into<String>,
        delivery: Delivery,
        agent: Option<String>,
        model: Option<String>,
        now_ms: u64,
    ) -> Vec<QueueEffect> {
        let cleaned = text.into();
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let id = format!("qp_{}_{}", now_ms, self.next_seq);
        self.next_seq = self.next_seq.saturating_add(1);
        let prompt = QueuedPrompt {
            id,
            text: trimmed.to_string(),
            delivery,
            agent,
            model,
            enqueued_at_ms: now_ms,
        };
        self.apply_event(QueueEvent::Enqueue { prompt, now_ms })
    }

    /// Starts inline editing for `prompt_id`, stashing any unsent composer draft.
    /// Safe while an RPC is in flight (`QueueState::EditingWhileMutating`).
    pub fn begin_inline_edit(
        &mut self,
        prompt_id: &str,
        composer_draft: Option<String>,
    ) -> Vec<QueueEffect> {
        self.apply_event(QueueEvent::BeginEdit {
            prompt_id: prompt_id.to_string(),
            composer_draft,
        })
    }

    /// Updates the in-progress inline edit buffer as the user types in the composer.
    pub fn update_inline_edit_text(&mut self, text: impl Into<String>) {
        if self.is_editing() {
            let _ = self.apply_event(QueueEvent::UpdateEditText { text: text.into() });
        }
    }

    /// Commits the active inline edit (`QueueEvent::CommitEdit`).
    pub fn save_inline_edit(&mut self, now_ms: u64) -> Vec<QueueEffect> {
        self.apply_event(QueueEvent::CommitEdit { now_ms })
    }

    /// Cancels inline editing and restores the stashed composer draft.
    pub fn cancel_inline_edit(&mut self) -> Vec<QueueEffect> {
        self.apply_event(QueueEvent::CancelEdit)
    }

    /// Requests undo/removal of a queued prompt on [`WriteLane::Control`].
    pub fn request_undo(&mut self, prompt_id: &str, now_ms: u64) -> Vec<QueueEffect> {
        self.apply_event(QueueEvent::Undo {
            prompt_id: prompt_id.to_string(),
            now_ms,
        })
    }

    /// Moves the queued prompt at `idx` one position earlier in delivery order.
    pub fn move_item_up(&mut self, idx: usize, now_ms: u64) -> Vec<QueueEffect> {
        if idx == 0 || idx >= self.items().len() {
            return Vec::new();
        }
        let mut ids: Vec<String> = self.items().iter().map(|p| p.id.clone()).collect();
        ids.swap(idx - 1, idx);
        self.apply_event(QueueEvent::Reorder {
            ordered_ids: ids,
            now_ms,
        })
    }

    /// Moves the queued prompt at `idx` one position later in delivery order.
    pub fn move_item_down(&mut self, idx: usize, now_ms: u64) -> Vec<QueueEffect> {
        if idx + 1 >= self.items().len() {
            return Vec::new();
        }
        let mut ids: Vec<String> = self.items().iter().map(|p| p.id.clone()).collect();
        ids.swap(idx, idx + 1);
        self.apply_event(QueueEvent::Reorder {
            ordered_ids: ids,
            now_ms,
        })
    }

    /// Promotes a queued prompt to `Delivery::QueueFirst` or `Delivery::Steer`.
    pub fn promote_item(
        &mut self,
        prompt_id: &str,
        delivery: Delivery,
        now_ms: u64,
    ) -> Vec<QueueEffect> {
        self.apply_event(QueueEvent::Promote {
            prompt_id: prompt_id.to_string(),
            delivery,
            now_ms,
        })
    }

    /// Acknowledges completion of an in-flight queue mutation fenced by `attempt`.
    pub fn on_mutation_succeeded(&mut self, attempt: Attempt) -> Vec<QueueEffect> {
        self.apply_event(QueueEvent::MutationSucceeded { attempt })
    }

    /// Handles a failed queue mutation; when `network_ambiguous` is true on an
    /// `Undo` RPC, `QueueMachine` enters the `UNDO_DOUBT_SECS` (60s) reconciliation window.
    pub fn on_mutation_failed(
        &mut self,
        attempt: Attempt,
        network_ambiguous: bool,
        now_ms: u64,
        error: impl Into<String>,
    ) -> Vec<QueueEffect> {
        let effects = self.apply_event(QueueEvent::MutationFailed {
            attempt,
            network_ambiguous,
            now_ms,
            error: error.into(),
        });
        if self.is_in_undo_doubt() {
            self.undo_doubt_notice = Some(format!(
                "Confirming queue undo after network interruption (reconciling up to {UNDO_DOUBT_SECS}s)…"
            ));
        }
        effects
    }

    /// Reconciles local queue items against authoritative server queue & delivered IDs.
    pub fn on_synced(
        &mut self,
        server_ids: Vec<String>,
        delivered_ids: Vec<String>,
        now_ms: u64,
    ) -> Vec<QueueEffect> {
        let effects = self.apply_event(QueueEvent::Synced {
            server_ids,
            delivered_ids,
            now_ms,
        });
        if !self.is_in_undo_doubt() {
            self.undo_doubt_notice = None;
        }
        effects
    }

    /// Advances mutation timeout & `UNDO_DOUBT_SECS` reconciliation timers.
    pub fn tick(&mut self, now_ms: u64) -> Vec<QueueEffect> {
        let effects = self.apply_event(QueueEvent::Tick { now_ms });
        if !self.is_in_undo_doubt() {
            self.undo_doubt_notice = None;
        }
        effects
    }

    /// Drains pending [`WriteLane::Control`] queue mutations for transport dispatch.
    pub fn drain_mutations(&mut self) -> Vec<DispatchedQueueMutation> {
        std::mem::take(&mut self.pending_mutations)
    }

    /// Consumes text that should be loaded into the composer for inline queue editing.
    pub fn take_editor_load(&mut self) -> Option<String> {
        self.pending_editor_load.take()
    }

    /// Consumes stashed or undo-restored draft text to restore into the composer.
    pub fn take_draft_restore(&mut self) -> Option<String> {
        self.pending_draft_restore.take()
    }

    /// Consumes a user click on the staged-revert "Redo / Unrevert" CTA.
    pub fn take_unrevert_request(&mut self) -> bool {
        std::mem::take(&mut self.pending_unrevert_request)
    }

    /// Applies an interactive [`QueueBarAction`] from the strip UI.
    pub fn handle_action(
        &mut self,
        action: QueueBarAction,
        composer_draft: Option<String>,
        now_ms: u64,
    ) -> Vec<QueueEffect> {
        match action {
            QueueBarAction::BeginEdit(id) => self.begin_inline_edit(&id, composer_draft),
            QueueBarAction::SaveEdit => self.save_inline_edit(now_ms),
            QueueBarAction::CancelEdit => self.cancel_inline_edit(),
            QueueBarAction::RequestUndo(id) => self.request_undo(&id, now_ms),
            QueueBarAction::MoveUp(idx) => self.move_item_up(idx, now_ms),
            QueueBarAction::MoveDown(idx) => self.move_item_down(idx, now_ms),
            QueueBarAction::Promote(id, delivery) => self.promote_item(&id, delivery, now_ms),
            QueueBarAction::RequestUnrevertRedo => {
                self.pending_unrevert_request = true;
                Vec::new()
            }
        }
    }

    fn apply_event(&mut self, event: QueueEvent) -> Vec<QueueEffect> {
        let effects = self.machine.step(event);
        for effect in &effects {
            match effect {
                QueueEffect::SendMutation { attempt, op } => {
                    self.last_error = None;
                    self.pending_mutations.push(DispatchedQueueMutation {
                        attempt: *attempt,
                        op: op.clone(),
                        lane: WriteLane::Control(self.session_id.clone()),
                    });
                }
                QueueEffect::LoadEditorText(text) => {
                    self.pending_editor_load = Some(text.clone());
                }
                QueueEffect::RestoreComposerDraft(text) => {
                    self.pending_draft_restore = Some(text.clone());
                }
                QueueEffect::BlockedByRevert { action } => {
                    self.staged_revert_banner = Some(format!(
                        "Cannot {action} queued prompt while session is in staged revert — unrevert (redo) first."
                    ));
                }
                QueueEffect::MutationTimedOut { op, .. } => {
                    self.undo_doubt_notice = None;
                    self.last_error = Some(format!("Queue action timed out ({:?}).", op));
                }
                QueueEffect::MutationError { error, .. } => {
                    self.undo_doubt_notice = None;
                    self.last_error = Some(error.clone());
                }
                QueueEffect::UndoDeliveredNotice { prompt_id } => {
                    self.undo_doubt_notice = Some(format!(
                        "Queued prompt {prompt_id} was already delivered before undo completed."
                    ));
                }
                QueueEffect::UndoConfirmedRestored { .. } => {
                    self.undo_doubt_notice = None;
                    self.last_error = None;
                }
                QueueEffect::StaleAttemptIgnored { .. } => {}
            }
        }
        effects
    }

    /// Renders the non-blocking Fabushi Prompt Queue & Steer strip above the composer.
    pub fn render<V: 'static>(
        &self,
        palette: &TdesktopThemePalette,
        lang_id: &str,
        cx: &mut Context<V>,
        on_action: impl Fn(&mut V, QueueBarAction, &mut Context<V>) + Clone + 'static,
    ) -> Option<AnyElement> {
        if !self.is_visible() {
            return None;
        }
        let is_zh = lang_id.starts_with("zh");
        let is_apple = palette.is_apple_style();
        let is_dark = palette.mode.is_dark();
        let ob = palette.openbot_palette();
        let pal = *palette;
        let bg: Rgba = if is_apple {
            if is_dark {
                rgb(0x18191D).into()
            } else {
                rgb(0xFFFFFF).into()
            }
        } else {
            rgb(pal.card_bg).into()
        };
        let border: Rgba = if is_apple {
            if is_dark {
                rgb(0x2B2D35).into()
            } else {
                rgb(0xE2E4EA).into()
            }
        } else {
            rgb(pal.border_fg).into()
        };
        let muted: Rgba = if is_apple {
            ob.text_muted()
        } else {
            rgb(pal.text_secondary).into()
        };
        let primary: Rgba = if is_apple {
            ob.text_primary()
        } else {
            rgb(pal.text_primary).into()
        };

        let items = self.items().to_vec();
        let total = items.len();
        let reverted = self.is_reverted();
        let editing_id = self.editing_prompt_id().map(str::to_string);
        let editing_while_mutating = self.is_editing_while_mutating();
        let mutating = self.is_mutating();
        let in_undo_doubt = self.is_in_undo_doubt();

        let status_label = if editing_while_mutating {
            Some((
                if is_zh {
                    "同步中 · 行内编辑"
                } else {
                    "Editing while syncing"
                },
                0xE67E22u32,
            ))
        } else if in_undo_doubt {
            Some((
                if is_zh {
                    "撤回确认中"
                } else {
                    "Confirming undo"
                },
                0xE67E22u32,
            ))
        } else if mutating {
            Some((
                if is_zh {
                    "控制通道同步中"
                } else {
                    "Syncing"
                },
                pal.accent,
            ))
        } else {
            None
        };

        let header_title = if is_zh {
            format!("Fabushi 队列 ({total})")
        } else {
            format!("Fabushi Queue ({total})")
        };
        let shortcut_hint = if is_zh {
            "Enter 入队 · Alt+Enter 优先 · Mod+Enter 引导"
        } else {
            "Enter Queue · Alt+Enter Next · Mod+Enter Steer"
        };

        let redo_cb = on_action.clone();
        let save_cb = on_action.clone();
        let cancel_cb = on_action.clone();

        Some(
            div()
                .id("fabushi-prompt-queue-bar")
                .mb(px(6.0))
                .w_full()
                .rounded(px(12.0))
                .bg(bg)
                .border_1()
                .border_color(border)
                .px(px(10.0))
                .py(px(7.0))
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(primary)
                                        .child(header_title),
                                )
                                .when_some(status_label, |row, (lbl, col)| {
                                    row.child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(999.0))
                                            .bg(TdesktopThemePalette::rgba_with_alpha(col, 0.16))
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(col))
                                            .child(lbl),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(muted)
                                .child(shortcut_hint),
                        ),
                )
                .when_some(self.staged_revert_banner.clone(), |col, msg| {
                    let cb = redo_cb.clone();
                    col.child(
                        div()
                            .id("prompt-queue-revert-guard-banner")
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(8.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(0xE67E22, 0.14))
                            .border_1()
                            .border_color(TdesktopThemePalette::rgba_with_alpha(0xE67E22, 0.45))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(11.0))
                                    .text_color(rgb(0xE67E22))
                                    .child(msg),
                            )
                            .child(
                                div()
                                    .id("prompt-queue-unrevert-redo-btn")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .bg(rgb(0xE67E22))
                                    .cursor_pointer()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            cb(this, QueueBarAction::RequestUnrevertRedo, cx);
                                        }),
                                    )
                                    .child(if is_zh {
                                        "恢复重做"
                                    } else {
                                        "Redo / Unrevert"
                                    }),
                            ),
                    )
                })
                .when_some(self.undo_doubt_notice.clone(), |col, notice| {
                    col.child(
                        div()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(7.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.12))
                            .text_size(px(11.0))
                            .text_color(rgb(pal.accent))
                            .child(notice),
                    )
                })
                .when_some(self.last_error.clone(), |col, err| {
                    col.child(
                        div()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(7.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(0xE74C3C, 0.14))
                            .text_size(px(11.0))
                            .text_color(rgb(0xE74C3C))
                            .child(err),
                    )
                })
                .children(items.into_iter().enumerate().map(|(idx, item)| {
                    let is_row_editing = editing_id.as_deref() == Some(item.id.as_str());
                    let badge_col = match item.delivery {
                        Delivery::Steer => 0xE67E22u32,
                        Delivery::QueueFirst => 0x27AE60u32,
                        Delivery::Queue => pal.accent,
                    };
                    let badge_lbl = Self::delivery_badge_label(item.delivery, is_zh);
                    let id_edit = item.id.clone();
                    let id_steer = item.id.clone();
                    let id_undo = item.id.clone();
                    let edit_cb = on_action.clone();
                    let up_cb = on_action.clone();
                    let down_cb = on_action.clone();
                    let steer_cb = on_action.clone();
                    let undo_cb = on_action.clone();
                    let save_row_cb = save_cb.clone();
                    let cancel_row_cb = cancel_cb.clone();
                    let can_up = !reverted && idx > 0;
                    let can_down = !reverted && idx + 1 < total;
                    let row_bg: Rgba = if is_row_editing {
                        TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.12)
                    } else if is_apple {
                        ob.bg_control()
                    } else {
                        rgb(pal.input_bg).into()
                    };

                    let preview_text =
                        crate::views::composer::format_compact_queue_preview(&item.text, is_zh);
                    div()
                        .id(SharedString::from(format!("prompt-queue-row-{idx}")))
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .bg(row_bg)
                        .overflow_hidden()
                        .when(is_row_editing, |d| d.border_1().border_color(rgb(pal.accent)))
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
                                        .px(px(5.5))
                                        .py(px(1.5))
                                        .rounded(px(5.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(badge_col, 0.16))
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(badge_col))
                                        .child(badge_lbl),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(12.0))
                                        .text_color(primary)
                                        .child(preview_text),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .when(is_row_editing, |acts| {
                                    acts.child(
                                        div()
                                            .id(SharedString::from(format!("pq-save-{idx}")))
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .bg(rgb(pal.accent))
                                            .cursor_pointer()
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xFFFFFF))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    save_row_cb(
                                                        this,
                                                        QueueBarAction::SaveEdit,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(if is_zh { "保存" } else { "Save" }),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("pq-cancel-{idx}")))
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .border_1()
                                            .border_color(border)
                                            .cursor_pointer()
                                            .text_size(px(10.5))
                                            .text_color(muted)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    cancel_row_cb(
                                                        this,
                                                        QueueBarAction::CancelEdit,
                                                        cx,
                                                    );
                                                }),
                                            )
                                            .child(if is_zh { "取消" } else { "Cancel" }),
                                    )
                                })
                                .when(!is_row_editing, |acts| {
                                    acts.when(can_up, |a| {
                                        a.child(
                                            div()
                                                .id(SharedString::from(format!("pq-up-{idx}")))
                                                .px(px(5.0))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .cursor_pointer()
                                                .text_size(px(10.5))
                                                .text_color(muted)
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        up_cb(
                                                            this,
                                                            QueueBarAction::MoveUp(idx),
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child("↑"),
                                        )
                                    })
                                    .when(can_down, |a| {
                                        a.child(
                                            div()
                                                .id(SharedString::from(format!("pq-down-{idx}")))
                                                .px(px(5.0))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .cursor_pointer()
                                                .text_size(px(10.5))
                                                .text_color(muted)
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        down_cb(
                                                            this,
                                                            QueueBarAction::MoveDown(idx),
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child("↓"),
                                        )
                                    })
                                    .when(!reverted && item.delivery != Delivery::Steer, |a| {
                                        let sid = id_steer.clone();
                                        a.child(
                                            div()
                                                .id(SharedString::from(format!("pq-steer-{idx}")))
                                                .px(px(5.5))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .bg(TdesktopThemePalette::rgba_with_alpha(
                                                    0xE67E22, 0.14,
                                                ))
                                                .cursor_pointer()
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(0xE67E22))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        steer_cb(
                                                            this,
                                                            QueueBarAction::Promote(
                                                                sid.clone(),
                                                                Delivery::Steer,
                                                            ),
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child(if is_zh { "引导" } else { "Steer" }),
                                        )
                                    })
                                    .when(!reverted, |a| {
                                        let eid = id_edit.clone();
                                        let uid = id_undo.clone();
                                        a.child(
                                            div()
                                                .id(SharedString::from(format!("pq-edit-{idx}")))
                                                .px(px(5.5))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .border_1()
                                                .border_color(border)
                                                .cursor_pointer()
                                                .text_size(px(10.0))
                                                .text_color(primary)
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        edit_cb(
                                                            this,
                                                            QueueBarAction::BeginEdit(eid.clone()),
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child(if is_zh { "编辑" } else { "Edit" }),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("pq-undo-{idx}")))
                                                .px(px(5.5))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .bg(TdesktopThemePalette::rgba_with_alpha(
                                                    0xE74C3C, 0.14,
                                                ))
                                                .cursor_pointer()
                                                .text_size(px(10.0))
                                                .text_color(rgb(0xE74C3C))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        undo_cb(
                                                            this,
                                                            QueueBarAction::RequestUndo(
                                                                uid.clone(),
                                                            ),
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child(if is_zh { "撤回" } else { "Undo" }),
                                        )
                                    })
                                }),
                        )
                }))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn prompt_queue_bar_delivery_modifiers_and_control_lane() {
        assert_eq!(
            PromptQueueBar::delivery_for_submit_modifiers(false, false),
            Delivery::Queue
        );
        assert_eq!(
            PromptQueueBar::delivery_for_submit_modifiers(true, false),
            Delivery::QueueFirst
        );
        assert_eq!(
            PromptQueueBar::delivery_for_submit_modifiers(false, true),
            Delivery::Steer
        );

        let mut bar = PromptQueueBar::new();
        bar.enqueue_prompt("first queued", Delivery::Queue, None, None, 1_000);
        bar.enqueue_prompt("jump ahead", Delivery::QueueFirst, None, None, 1_010);
        bar.enqueue_prompt("steer now", Delivery::Steer, None, None, 1_020);

        let texts: Vec<&str> = bar.items().iter().map(|p| p.text.as_str()).collect();
        assert_eq!(texts, vec!["steer now", "jump ahead", "first queued"]);

        let dispatched = bar.drain_mutations();
        assert_eq!(dispatched.len(), 3);
        assert!(dispatched.iter().all(|m| m.lane.is_control()));
    }

    #[std::prelude::v1::test]
    fn prompt_queue_bar_inline_edit_while_mutating_and_undo_doubt() {
        let mut bar = PromptQueueBar::new();
        bar.enqueue_prompt("initial prompt", Delivery::Queue, None, None, 2_000);
        let first_attempt = bar.drain_mutations()[0].attempt;
        let prompt_id = bar.items()[0].id.clone();

        // Begin inline edit while Enqueue mutation is still in flight -> EditingWhileMutating
        bar.begin_inline_edit(&prompt_id, Some("unsent draft".to_string()));
        assert!(bar.is_editing_while_mutating());
        assert_eq!(bar.take_editor_load().as_deref(), Some("initial prompt"));

        bar.update_inline_edit_text("refined prompt");
        bar.save_inline_edit(2_050);
        assert_eq!(bar.take_draft_restore().as_deref(), Some("unsent draft"));
        assert_eq!(bar.items()[0].text, "refined prompt");

        // Completing the first mutation flushes the queued Edit mutation on WriteLane::Control
        bar.on_mutation_succeeded(first_attempt);
        let follow_up = bar.drain_mutations();
        assert_eq!(follow_up.len(), 1);
        assert!(follow_up[0].lane.is_control());
        bar.on_mutation_succeeded(follow_up[0].attempt);

        // Undo with ambiguous network loss enters UNDO_DOUBT_SECS reconciliation window
        bar.request_undo(&prompt_id, 3_000);
        let undo_attempt = bar.drain_mutations()[0].attempt;
        bar.on_mutation_failed(undo_attempt, true, 3_100, "connection reset");
        assert!(bar.is_in_undo_doubt());
        assert!(bar.undo_doubt_notice.is_some());

        // Server snapshot without prompt_id confirms undo & restores text to composer
        bar.on_synced(Vec::new(), Vec::new(), 5_000);
        assert!(!bar.is_in_undo_doubt());
        assert!(bar.is_empty());
        assert_eq!(bar.take_draft_restore().as_deref(), Some("refined prompt"));
    }

    #[std::prelude::v1::test]
    fn prompt_queue_bar_staged_revert_blocks_edit_and_reorder() {
        let mut bar = PromptQueueBar::new();
        bar.enqueue_prompt("a", Delivery::Queue, None, None, 1_000);
        bar.enqueue_prompt("b", Delivery::Queue, None, None, 1_010);
        let _ = bar.drain_mutations();
        let id_a = bar.items()[0].id.clone();

        bar.set_reverted(true);
        assert!(bar.is_reverted());
        assert!(bar.staged_revert_banner.is_some());

        let edit_eff = bar.begin_inline_edit(&id_a, None);
        assert!(matches!(
            edit_eff.first(),
            Some(QueueEffect::BlockedByRevert { .. })
        ));
        let reorder_eff = bar.move_item_down(0, 1_100);
        assert!(matches!(
            reorder_eff.first(),
            Some(QueueEffect::BlockedByRevert { .. })
        ));
        assert_eq!(bar.items()[0].text, "a");
        assert_eq!(bar.items()[1].text, "b");
    }
}
