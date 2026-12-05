//! OpenBot Steerable FIFO `QueuePanel` (`steerRefused` guard) and Duplex `VoicePill` (`OB-F16`).
//!
//! Mirrors `QueuePanel.tsx`, `ConversationComposer.tsx` (`steerRefused`), and `VoicePill.tsx`:
//! - FIFO queued deliveries (`QUEUE_REORDER_LIMIT = 100`) with drag/drop + `Alt+Up`/`Alt+Down` reorder
//! - Pause / Resume drain, 10-minute `QUEUE_EDIT_HOLD_MS = 600_000` edit hold + confirm-delete guard
//! - Routine-turn `steerRefused` guard disabling `Tab` steer & row Steer button with `"Not steered"`
//!   badge + `"Routine run"` tooltip (distinct from `provider-unsupported` and `steer-failed`)
//! - Duplex `VoicePill` with `PILL_LEVELS = 12` GPUI `canvas(...)` `VoiceWaveform`, phases
//!   (`Starting`, `Listening`, `Thinking`, `Speaking`, `Offline`), `Open` / `Push` talk modes,
//!   mute, interrupt, cyclic TTS speed (`SPEECH_SPEEDS`), and end-call control.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use gpui::prelude::FluentBuilder;
use gpui::*;
use fabushi_ui_specs::contracts::avatar::AvatarMood;
use fabushi_ui_specs::contracts::limits::INPUT_LIMITS;
use fabushi_ui_specs::contracts::queue::{
    QUEUE_EDIT_HOLD_MS as CONTRACT_QUEUE_EDIT_HOLD_MS, QueueDelivery, QueueDeliveryStatus,
    QueueHold, QueueSender, QueueSteerFallback, routine_runs_turn,
};
use fabushi_ui_specs::contracts::voice::{SPEECH_SPEEDS, next_speech_speed};
use serde::{Deserialize, Serialize};

use crate::components::bloub_avatar::{AgentAvatarProps, render_agent_avatar};
use crate::theme::openbot_palette::OpenBotPalette;
use crate::theme::{IconName, tg_icon_rgba};

/// 10-minute edit hold (`600_000 ms`) while a queued delivery is being edited in the composer.
pub const QUEUE_EDIT_HOLD_MS: u64 = CONTRACT_QUEUE_EDIT_HOLD_MS;
/// Maximum queue items allowed in a single reorder operation (`100`).
pub const QUEUE_REORDER_LIMIT: usize = INPUT_LIMITS.queue_reorder;
/// Exact live waveform bar count inside `VoicePill`.
pub const PILL_LEVELS: usize = 12;
/// Badge displayed on a queue item when steering was refused on a routine turn.
pub const ROUTINE_STEER_BADGE: &str = "Not steered";
/// Tooltip displayed alongside `ROUTINE_STEER_BADGE` when active turn is a routine run.
pub const ROUTINE_STEER_TOOLTIP: &str = "Routine run";

/// Visual row model representing a single FIFO entry inside [`QueuePanelState`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuePanelItem {
    pub delivery_id: String,
    pub text: String,
    pub sender: QueueSender,
    pub status: QueueDeliveryStatus,
    pub position: u32,
    pub attachment_count: usize,
    pub editing: bool,
    pub steer_fallback: Option<QueueSteerFallback>,
    pub routine_steer_refused: bool,
}

impl QueuePanelItem {
    pub fn new(
        delivery_id: impl Into<String>,
        text: impl Into<String>,
        sender: QueueSender,
        position: u32,
    ) -> Self {
        Self {
            delivery_id: delivery_id.into(),
            text: text.into(),
            sender,
            status: QueueDeliveryStatus::Queued,
            position,
            attachment_count: 0,
            editing: false,
            steer_fallback: None,
            routine_steer_refused: false,
        }
    }

    pub fn from_delivery(delivery: &QueueDelivery, fallback_position: u32) -> Self {
        Self {
            delivery_id: delivery.id.clone(),
            text: delivery.text.clone(),
            sender: delivery.sender.clone(),
            status: delivery.status,
            position: delivery.position.unwrap_or(fallback_position),
            attachment_count: delivery.attachments.len(),
            editing: delivery.editing.unwrap_or(false),
            steer_fallback: delivery.steer_fallback,
            routine_steer_refused: false,
        }
    }
}

/// Active 10-minute edit hold on a queued message with confirm-delete protection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueEditLock {
    pub delivery_id: String,
    pub edit_id: String,
    pub started_at_ms: u64,
    pub expires_at_ms: u64,
    pub confirm_delete_pending: bool,
}

impl QueueEditLock {
    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms
    }

    pub fn remaining_ms(&self, now_ms: u64) -> u64 {
        self.expires_at_ms.saturating_sub(now_ms)
    }
}

/// Steerability evaluation for active turn + `Tab` steer shortcut (`steerRefused` guard).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteerEvaluation {
    pub can_steer: bool,
    pub steer_refused: bool,
    pub steered_on_tab: bool,
    pub fallback_reason: Option<String>,
    pub badge_label: Option<String>,
    pub tooltip: Option<String>,
}

/// Evaluates whether steering into the active turn is permitted or refused (`Routine run`).
pub fn evaluate_steer(active_turn_routine: bool, press_tab: bool) -> SteerEvaluation {
    if active_turn_routine {
        SteerEvaluation {
            can_steer: false,
            steer_refused: press_tab,
            steered_on_tab: false,
            fallback_reason: Some("routine-run".to_string()),
            badge_label: Some(ROUTINE_STEER_BADGE.to_string()),
            tooltip: Some(ROUTINE_STEER_TOOLTIP.to_string()),
        }
    } else {
        SteerEvaluation {
            can_steer: true,
            steer_refused: false,
            steered_on_tab: press_tab,
            fallback_reason: None,
            badge_label: None,
            tooltip: None,
        }
    }
}

/// Returns `(badge, tooltip)` for non-routine steer fallbacks (`provider-unsupported` / `steer-failed`).
pub const fn steer_fallback_copy(fallback: QueueSteerFallback) -> (&'static str, &'static str) {
    match fallback {
        QueueSteerFallback::ProviderUnsupported => (
            "Not steered",
            "Current provider does not support steering active turns",
        ),
        QueueSteerFallback::SteerFailed => (
            "Not steered",
            "Steer attempt failed; kept queued for next turn",
        ),
    }
}

/// Steerable FIFO queue panel state positioned above the OpenBot composer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuePanelState {
    pub items: Vec<QueuePanelItem>,
    pub paused: bool,
    pub active_turn_id: Option<String>,
    pub active_turn_routine: bool,
    pub edit_lock: Option<QueueEditLock>,
    pub dragging_index: Option<usize>,
    pub drag_target_index: Option<usize>,
    pub hold: Option<QueueHold>,
}

impl QueuePanelState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_item(
        &mut self,
        delivery_id: impl Into<String>,
        text: impl Into<String>,
        sender: QueueSender,
    ) -> Result<usize, String> {
        if self.items.len() >= QUEUE_REORDER_LIMIT {
            return Err(format!(
                "Queue item count exceeds maximum reorder limit of {QUEUE_REORDER_LIMIT}."
            ));
        }
        let pos = (self.items.len() + 1) as u32;
        self.items.push(QueuePanelItem::new(delivery_id, text, sender, pos));
        Ok(self.items.len())
    }

    /// Reorders item at `from` to `to` (supports pointer drag-drop and `Alt+Up`/`Alt+Down`).
    pub fn reorder(&mut self, from: usize, to: usize) -> Result<(), String> {
        if self.items.len() > QUEUE_REORDER_LIMIT {
            return Err(format!(
                "Cannot reorder more than {QUEUE_REORDER_LIMIT} queued items."
            ));
        }
        if from >= self.items.len() || to >= self.items.len() {
            return Err(format!(
                "Queue reorder indices ({from} -> {to}) out of bounds for {} items.",
                self.items.len()
            ));
        }
        if from != to {
            let item = self.items.remove(from);
            self.items.insert(to, item);
            self.reindex_positions();
        }
        Ok(())
    }

    /// Keyboard `Alt+ArrowUp` (`move_up = true`) / `Alt+ArrowDown` (`move_up = false`) reorder.
    pub fn move_with_alt_arrow(&mut self, index: usize, move_up: bool) -> Result<usize, String> {
        if index >= self.items.len() {
            return Err(format!("Queue row index {index} out of bounds."));
        }
        let target = if move_up {
            index.saturating_sub(1)
        } else {
            (index + 1).min(self.items.len().saturating_sub(1))
        };
        self.reorder(index, target)?;
        Ok(target)
    }

    /// Applies an explicit delivery-id permutation, rejecting stale or partial lists.
    pub fn apply_delivery_id_order(&mut self, ordered_ids: &[String]) -> Result<(), String> {
        if ordered_ids.len() > QUEUE_REORDER_LIMIT {
            return Err(format!(
                "Queue reorder limit exceeded: max {QUEUE_REORDER_LIMIT} delivery IDs."
            ));
        }
        if ordered_ids.len() != self.items.len() {
            return Err(
                "Stale queue order: delivery ID list does not match current queued items."
                    .to_string(),
            );
        }
        let seen: HashSet<&str> = ordered_ids.iter().map(String::as_str).collect();
        if seen.len() != ordered_ids.len() {
            return Err("Invalid queue order: duplicate delivery IDs detected.".to_string());
        }
        let mut by_id: HashMap<String, QueuePanelItem> = self
            .items
            .drain(..)
            .map(|item| (item.delivery_id.clone(), item))
            .collect();
        let mut reordered = Vec::with_capacity(ordered_ids.len());
        for id in ordered_ids {
            if let Some(item) = by_id.remove(id) {
                reordered.push(item);
            } else {
                // Restore original items before failing.
                self.items = reordered;
                self.items.extend(by_id.into_values());
                self.reindex_positions();
                return Err(format!(
                    "Stale queue order: delivery '{id}' is no longer in the queue."
                ));
            }
        }
        self.items = reordered;
        self.reindex_positions();
        Ok(())
    }

    fn reindex_positions(&mut self) {
        for (idx, item) in self.items.iter_mut().enumerate() {
            item.position = (idx + 1) as u32;
        }
    }
}

impl QueuePanelState {
    pub fn pause(&mut self) {
        self.paused = true;
    }

    pub fn resume(&mut self) {
        self.paused = false;
    }

    /// Synchronizes `active_turn_routine` from raw `fabushi_ui_specs::contracts::queue::QueueDelivery` rows.
    pub fn sync_from_deliveries(&mut self, deliveries: &[QueueDelivery], active_turn_id: Option<&str>) {
        self.active_turn_id = active_turn_id.map(ToString::to_string);
        self.active_turn_routine = routine_runs_turn(deliveries, active_turn_id);
        self.items = deliveries
            .iter()
            .filter(|d| d.status == QueueDeliveryStatus::Queued)
            .enumerate()
            .map(|(i, d)| QueuePanelItem::from_delivery(d, (i + 1) as u32))
            .collect();
    }

    /// Begins editing `delivery_id`, establishing a 10-minute (`QUEUE_EDIT_HOLD_MS`) edit lock.
    pub fn begin_edit(&mut self, delivery_id: &str) -> Result<&QueueEditLock, String> {
        let now_ms = Utc::now().timestamp_millis().max(0) as u64;
        self.begin_edit_at(delivery_id, now_ms)
    }

    /// Deterministic timestamp variant of [`Self::begin_edit`] for headless testing.
    pub fn begin_edit_at(
        &mut self,
        delivery_id: &str,
        now_ms: u64,
    ) -> Result<&QueueEditLock, String> {
        let Some(pos) = self
            .items
            .iter()
            .position(|item| item.delivery_id == delivery_id)
        else {
            return Err(format!("Queued delivery '{delivery_id}' not found for editing."));
        };

        for item in &mut self.items {
            item.editing = false;
        }
        self.items[pos].editing = true;

        self.edit_lock = Some(QueueEditLock {
            delivery_id: delivery_id.to_string(),
            edit_id: format!("edit-{delivery_id}-{now_ms}"),
            started_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(QUEUE_EDIT_HOLD_MS),
            confirm_delete_pending: false,
        });
        Ok(self.edit_lock.as_ref().expect("just inserted edit lock"))
    }

    /// Cancels an active edit hold and clears `editing` state on queued items.
    pub fn cancel_edit(&mut self) {
        self.edit_lock = None;
        for item in &mut self.items {
            item.editing = false;
        }
    }

    /// Saves updated text back into the currently held delivery and releases the edit lock.
    pub fn save_edit(&mut self, updated_text: impl Into<String>) -> Result<(), String> {
        let Some(lock) = self.edit_lock.take() else {
            return Err("No active queue edit lock to save.".to_string());
        };
        let text = updated_text.into();
        if text.trim().is_empty() {
            self.edit_lock = Some(lock);
            return Err("Edited queued message text cannot be empty.".to_string());
        }
        if let Some(item) = self
            .items
            .iter_mut()
            .find(|i| i.delivery_id == lock.delivery_id)
        {
            item.text = text;
            item.editing = false;
            Ok(())
        } else {
            Err(format!("Queued delivery '{}' no longer exists.", lock.delivery_id))
        }
    }

    /// Requests deletion of a queued delivery. If the item is protected by an active edit hold
    /// and `confirmed == false`, arms `confirm_delete_pending = true` and returns `Ok(false)`.
    pub fn request_delete(&mut self, delivery_id: &str, confirmed: bool) -> Result<bool, String> {
        if let Some(lock) = self.edit_lock.as_mut()
            && lock.delivery_id == delivery_id
            && !confirmed
        {
            lock.confirm_delete_pending = true;
            return Ok(false);
        }
        let before = self.items.len();
        self.items.retain(|item| item.delivery_id != delivery_id);
        if self.items.len() == before {
            return Err(format!("Queued delivery '{delivery_id}' not found."));
        }
        if self
            .edit_lock
            .as_ref()
            .is_some_and(|lock| lock.delivery_id == delivery_id)
        {
            self.edit_lock = None;
        }
        self.reindex_positions();
        Ok(true)
    }

    /// Releases the edit hold if its 10-minute (`QUEUE_EDIT_HOLD_MS`) window has elapsed.
    pub fn sweep_expired_edit_lock(&mut self, now_ms: u64) -> bool {
        if self
            .edit_lock
            .as_ref()
            .is_some_and(|lock| lock.is_expired(now_ms))
        {
            self.cancel_edit();
            true
        } else {
            false
        }
    }

    /// Evaluates steering into the active turn with the `steerRefused` routine-run guard.
    pub fn evaluate_steer(&self, active_turn_routine: bool, press_tab: bool) -> SteerEvaluation {
        evaluate_steer(active_turn_routine, press_tab)
    }

    /// Convenience wrapper using `self.active_turn_routine`.
    pub fn evaluate_steer_for_state(&self, press_tab: bool) -> SteerEvaluation {
        evaluate_steer(self.active_turn_routine, press_tab)
    }

    /// Enqueues a busy follow-up delivery (if not already present) and evaluates `Tab` steer
    /// against `active_turn_routine`, updating the queued item's running/refused state (`PAIR-19`).
    pub fn enqueue_and_steer_on_tab(
        &mut self,
        delivery_id: &str,
        text: &str,
        active_turn_routine: bool,
    ) -> (SteerEvaluation, bool) {
        self.active_turn_routine = active_turn_routine;
        if !self.items.iter().any(|i| i.delivery_id == delivery_id) {
            let _ = self.push_item(delivery_id, text, QueueSender::User);
        }
        let eval = self.evaluate_steer_for_state(true);
        let mut steered = false;
        let target_idx = self
            .items
            .iter()
            .position(|i| i.delivery_id == delivery_id)
            .or_else(|| (!self.items.is_empty()).then_some(0));
        if let Some(target) = target_idx.and_then(|idx| self.items.get_mut(idx)) {
            if eval.steered_on_tab {
                target.status = QueueDeliveryStatus::Running;
                target.routine_steer_refused = false;
                steered = true;
            } else if eval.steer_refused {
                target.routine_steer_refused = true;
            }
        }
        (eval, steered)
    }

    /// Drains all queued items and clears transient edit/drag locks when returning to idle (`PAIR-19`).
    pub fn drain_all(&mut self) -> usize {
        let drained = self.items.len();
        self.items.clear();
        self.edit_lock = None;
        self.dragging_index = None;
        self.drag_target_index = None;
        self.paused = false;
        drained
    }
}

fn palette_color(palette: &OpenBotPalette, token: &str, fallback: u32) -> Rgba {
    palette.rgba(token).unwrap_or_else(|| rgb(fallback))
}

fn sender_badge(sender: &QueueSender) -> String {
    match sender {
        QueueSender::User => "You".to_string(),
        QueueSender::Agent { agent_id } => format!("@{agent_id}"),
        QueueSender::Routine { routine_name, .. } => format!("Routine · {routine_name}"),
    }
}


pub const COMPOSER_STACK_RADIUS_PX: f32 = 14.0;
pub const COMPOSER_STACK_OVERLAP_BOTTOM_PX: f32 = 24.0;
pub const COMPOSER_STACK_Z_INDEX: usize = 10;
pub const COMPOSER_PILL_Z_INDEX: usize = 11;
pub const COMPOSER_STACK_ROW_HEIGHT_PX: f32 = 29.0;
pub const COMPOSER_STACK_MAX_VISIBLE_ROWS: usize = 7;
pub const COMPOSER_REPLY_PREVIEW_MIN_HEIGHT_PX: f32 = 42.0;
pub const COMPOSER_OPEN_WAITS_MAX: usize = 20;
pub const COMPOSER_NOTICE_MAX_BODY_CHARS: usize = 240;

/// Dismissible tucked notice card (`ComposerNotice`) with optional copy-details reference (`UI-F14-06`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposerNoticeState {
    pub title: Option<String>,
    pub body: String,
    pub reference: Option<String>,
    pub dismissible: bool,
}

impl ComposerNoticeState {
    pub fn is_truncated(&self) -> bool {
        self.body.chars().count() > COMPOSER_NOTICE_MAX_BODY_CHARS
    }

    pub fn has_copy_details(&self) -> bool {
        self.reference
            .as_deref()
            .is_some_and(|r| !r.trim().is_empty())
            || self.is_truncated()
    }
}

pub struct ComposerStackInput<'a> {
    pub queue_items: &'a [String],
    pub queue_can_steer: bool,
    pub reply_sender: Option<&'a str>,
    pub awaiting_tasks: &'a [String],
    pub awaiting_all_settled: bool,
    pub stopped_tasks: &'a [String],
    pub open_waits_count: usize,
    pub notice: Option<&'a ComposerNoticeState>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComposerStackLayoutSnapshot {
    pub visible: bool,
    pub height_px: f32,
    pub radius_px: f32,
    pub overlap_bottom_px: f32,
    pub z_index: usize,
    pub composer_z_index: usize,
    pub queue_row_height_px: f32,
    pub queue_items: Vec<String>,
    pub queue_visible_rows: usize,
    pub queue_can_steer: bool,
    pub reply_preview_visible: bool,
    pub reply_preview_min_height_px: f32,
    pub reply_preview_sender: Option<String>,
    pub awaiting_visible: bool,
    pub awaiting_title: &'static str,
    pub awaiting_tasks: Vec<String>,
    pub awaiting_dismiss_available: bool,
    pub stopped_visible: bool,
    pub stopped_tasks: Vec<String>,
    pub open_waits_count: usize,
    pub notice_visible: bool,
    pub notice_has_copy_details: bool,
    pub notice_truncated: bool,
}

/// Computes the single-source-of-truth tucked `.composer-stack` geometry consumed directly by
/// `render_bot_fusion_composer_strip` (`UI-F14`).
pub fn compute_composer_stack_layout(input: &ComposerStackInput<'_>) -> ComposerStackLayoutSnapshot {
    let queue_visible_rows = input.queue_items.len().min(COMPOSER_STACK_MAX_VISIBLE_ROWS);
    let reply_preview_visible = input
        .reply_sender
        .is_some_and(|s| !s.trim().is_empty());
    let awaiting_visible = !input.awaiting_tasks.is_empty();
    let stopped_visible = !input.stopped_tasks.is_empty();
    let open_waits_count = input.open_waits_count.min(COMPOSER_OPEN_WAITS_MAX);
    let notice_visible = input.notice.is_some();
    let visible = queue_visible_rows > 0
        || reply_preview_visible
        || awaiting_visible
        || stopped_visible
        || open_waits_count > 0
        || notice_visible;

    let mut height_px = 0.0_f32;
    if queue_visible_rows > 0 {
        height_px += 26.0 + (queue_visible_rows as f32) * COMPOSER_STACK_ROW_HEIGHT_PX;
    }
    if reply_preview_visible {
        height_px += COMPOSER_REPLY_PREVIEW_MIN_HEIGHT_PX;
    }
    if awaiting_visible {
        height_px += 28.0 + (input.awaiting_tasks.len().min(COMPOSER_STACK_MAX_VISIBLE_ROWS) as f32) * COMPOSER_STACK_ROW_HEIGHT_PX;
    }
    if stopped_visible {
        height_px += 28.0 + (input.stopped_tasks.len().min(COMPOSER_STACK_MAX_VISIBLE_ROWS) as f32) * COMPOSER_STACK_ROW_HEIGHT_PX;
    }
    if open_waits_count > 0 {
        height_px += COMPOSER_STACK_ROW_HEIGHT_PX;
    }
    if notice_visible {
        height_px += 40.0;
    }

    ComposerStackLayoutSnapshot {
        visible,
        height_px,
        radius_px: COMPOSER_STACK_RADIUS_PX,
        overlap_bottom_px: if visible {
            COMPOSER_STACK_OVERLAP_BOTTOM_PX
        } else {
            0.0
        },
        z_index: COMPOSER_STACK_Z_INDEX,
        composer_z_index: COMPOSER_PILL_Z_INDEX,
        queue_row_height_px: COMPOSER_STACK_ROW_HEIGHT_PX,
        queue_items: input.queue_items.to_vec(),
        queue_visible_rows,
        queue_can_steer: input.queue_can_steer,
        reply_preview_visible,
        reply_preview_min_height_px: COMPOSER_REPLY_PREVIEW_MIN_HEIGHT_PX,
        reply_preview_sender: input.reply_sender.map(str::to_string),
        awaiting_visible,
        awaiting_title: "Subtasks",
        awaiting_tasks: input.awaiting_tasks.to_vec(),
        awaiting_dismiss_available: awaiting_visible && input.awaiting_all_settled,
        stopped_visible,
        stopped_tasks: input.stopped_tasks.to_vec(),
        open_waits_count,
        notice_visible,
        notice_has_copy_details: input.notice.is_some_and(ComposerNoticeState::has_copy_details),
        notice_truncated: input.notice.is_some_and(ComposerNoticeState::is_truncated),
    }
}
