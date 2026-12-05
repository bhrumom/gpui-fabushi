//! Prompt queue and steering state machine (`QueueMachine`) with inline editing
//! during in-flight mutations (`EditingWhileMutating`), ambiguous undo-loss
//! reconciliation (`UNDO_DOUBT_SECS`), server-absence grace (`GONE_SECS`),
//! mutation timeouts (`MUTATION_TIMEOUT_SECS`), and reverted-session guards.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::attempt::{Attempt, AttemptCounter};
pub use super::queue_types::{
    Delivery, GONE_SECS, MUTATION_TIMEOUT_SECS, QueueEffect, QueueEvent, QueueMutationOp,
    QueueState, QueuedPrompt, UNDO_DOUBT_SECS,
};

const UNDO_DOUBT_MS: u64 = UNDO_DOUBT_SECS * 1000;
const GONE_MS: u64 = GONE_SECS * 1000;
const MUTATION_TIMEOUT_MS: u64 = MUTATION_TIMEOUT_SECS * 1000;

/// Pure prompt-queue state machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueMachine {
    state: QueueState,
    items: Vec<QueuedPrompt>,
    reverted: bool,
    attempts: AttemptCounter,
    missing_since_ms: BTreeMap<String, u64>,
    pending_edit_commit: Option<(String, String, u64)>,
}

impl QueueMachine {
    /// Creates an empty, idle [`QueueMachine`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the current [`QueueState`].
    #[inline]
    pub const fn state(&self) -> &QueueState {
        &self.state
    }

    /// Returns the current queued prompts in delivery order.
    #[inline]
    pub fn items(&self) -> &[QueuedPrompt] {
        &self.items
    }

    /// Returns `true` when the session is in staged-revert mode.
    #[inline]
    pub const fn is_reverted(&self) -> bool {
        self.reverted
    }

    /// Returns the latest minted [`Attempt`].
    #[inline]
    pub const fn current_attempt(&self) -> Attempt {
        self.attempts.current()
    }

    /// Pure transition function advancing the queue machine.
    pub fn step(&mut self, event: QueueEvent) -> Vec<QueueEffect> {
        match event {
            QueueEvent::SetReverted(reverted) => {
                self.reverted = reverted;
                Vec::new()
            }
            QueueEvent::Enqueue { prompt, now_ms } => {
                if self.reverted {
                    return vec![QueueEffect::BlockedByRevert {
                        action: "enqueue".to_string(),
                    }];
                }
                self.apply_enqueue_local(prompt.clone());
                self.start_mutation(QueueMutationOp::Enqueue { prompt }, now_ms)
            }
            QueueEvent::Reorder {
                ordered_ids,
                now_ms,
            } => {
                if self.reverted {
                    return vec![QueueEffect::BlockedByRevert {
                        action: "reorder".to_string(),
                    }];
                }
                self.apply_reorder_local(&ordered_ids);
                self.start_mutation(QueueMutationOp::Reorder { ordered_ids }, now_ms)
            }
            QueueEvent::Promote {
                prompt_id,
                delivery,
                now_ms,
            } => {
                if self.reverted {
                    return vec![QueueEffect::BlockedByRevert {
                        action: "promote".to_string(),
                    }];
                }
                if !self.apply_promote_local(&prompt_id, delivery) {
                    return Vec::new();
                }
                self.start_mutation(QueueMutationOp::Promote { prompt_id, delivery }, now_ms)
            }
            QueueEvent::BeginEdit {
                prompt_id,
                composer_draft,
            } => {
                if self.reverted {
                    return vec![QueueEffect::BlockedByRevert {
                        action: "edit".to_string(),
                    }];
                }
                let Some(item) = self.items.iter().find(|p| p.id == prompt_id) else {
                    return Vec::new();
                };
                let original_text = item.text.clone();
                let state = std::mem::take(&mut self.state);
                self.state = match state {
                    QueueState::Idle => QueueState::Editing {
                        prompt_id,
                        draft_stash: composer_draft,
                        edited_text: original_text.clone(),
                    },
                    QueueState::Editing { draft_stash, .. } => QueueState::Editing {
                        prompt_id,
                        draft_stash: draft_stash.or(composer_draft),
                        edited_text: original_text.clone(),
                    },
                    QueueState::Mutating {
                        attempt,
                        op,
                        started_at_ms,
                        doubt_until_ms,
                    } => QueueState::EditingWhileMutating {
                        prompt_id,
                        draft_stash: composer_draft,
                        edited_text: original_text.clone(),
                        attempt,
                        op,
                        started_at_ms,
                        doubt_until_ms,
                    },
                    QueueState::EditingWhileMutating {
                        draft_stash,
                        attempt,
                        op,
                        started_at_ms,
                        doubt_until_ms,
                        ..
                    } => QueueState::EditingWhileMutating {
                        prompt_id,
                        draft_stash: draft_stash.or(composer_draft),
                        edited_text: original_text.clone(),
                        attempt,
                        op,
                        started_at_ms,
                        doubt_until_ms,
                    },
                };
                vec![QueueEffect::LoadEditorText(original_text)]
            }
            QueueEvent::UpdateEditText { text } => {
                match &mut self.state {
                    QueueState::Editing { edited_text, .. }
                    | QueueState::EditingWhileMutating { edited_text, .. } => {
                        *edited_text = text;
                    }
                    _ => {}
                }
                Vec::new()
            }
            QueueEvent::CommitEdit { now_ms } => {
                if self.reverted {
                    return vec![QueueEffect::BlockedByRevert {
                        action: "commit_edit".to_string(),
                    }];
                }
                self.commit_edit(now_ms)
            }
            QueueEvent::CancelEdit => self.cancel_edit(),
            QueueEvent::Undo { prompt_id, now_ms } => {
                if self.reverted {
                    return vec![QueueEffect::BlockedByRevert {
                        action: "undo".to_string(),
                    }];
                }
                let Some(item) = self.items.iter().find(|p| p.id == prompt_id) else {
                    return Vec::new();
                };
                let original_text = item.text.clone();
                self.start_mutation(
                    QueueMutationOp::Undo {
                        prompt_id,
                        original_text,
                    },
                    now_ms,
                )
            }
            QueueEvent::MutationSucceeded { attempt } => self.on_mutation_succeeded(attempt),
            QueueEvent::MutationFailed {
                attempt,
                network_ambiguous,
                now_ms,
                error,
            } => self.on_mutation_failed(attempt, network_ambiguous, now_ms, error),
            QueueEvent::Synced {
                server_ids,
                delivered_ids,
                now_ms,
            } => self.on_synced(&server_ids, &delivered_ids, now_ms),
            QueueEvent::Tick { now_ms } => self.on_tick(now_ms),
        }
    }

    fn start_mutation(&mut self, op: QueueMutationOp, now_ms: u64) -> Vec<QueueEffect> {
        let attempt = self.attempts.next();
        let state = std::mem::take(&mut self.state);
        self.state = match state {
            QueueState::Editing {
                prompt_id,
                draft_stash,
                edited_text,
            }
            | QueueState::EditingWhileMutating {
                prompt_id,
                draft_stash,
                edited_text,
                ..
            } => QueueState::EditingWhileMutating {
                prompt_id,
                draft_stash,
                edited_text,
                attempt,
                op: op.clone(),
                started_at_ms: now_ms,
                doubt_until_ms: None,
            },
            QueueState::Idle | QueueState::Mutating { .. } => QueueState::Mutating {
                attempt,
                op: op.clone(),
                started_at_ms: now_ms,
                doubt_until_ms: None,
            },
        };
        vec![QueueEffect::SendMutation { attempt, op }]
    }

    fn commit_edit(&mut self, now_ms: u64) -> Vec<QueueEffect> {
        let state = std::mem::take(&mut self.state);
        match state {
            QueueState::Editing {
                prompt_id,
                draft_stash,
                edited_text,
            } => {
                if let Some(item) = self.items.iter_mut().find(|p| p.id == prompt_id) {
                    item.text = edited_text.clone();
                }
                let mut effects = self.start_mutation(
                    QueueMutationOp::Edit {
                        prompt_id,
                        new_text: edited_text,
                    },
                    now_ms,
                );
                if let Some(draft) = draft_stash {
                    effects.push(QueueEffect::RestoreComposerDraft(draft));
                }
                effects
            }
            QueueState::EditingWhileMutating {
                prompt_id,
                draft_stash,
                edited_text,
                attempt,
                op,
                started_at_ms,
                doubt_until_ms,
            } => {
                if let Some(item) = self.items.iter_mut().find(|p| p.id == prompt_id) {
                    item.text = edited_text.clone();
                }
                self.pending_edit_commit = Some((prompt_id, edited_text, now_ms));
                self.state = QueueState::Mutating {
                    attempt,
                    op,
                    started_at_ms,
                    doubt_until_ms,
                };
                draft_stash
                    .map(|draft| vec![QueueEffect::RestoreComposerDraft(draft)])
                    .unwrap_or_default()
            }
            other => {
                self.state = other;
                Vec::new()
            }
        }
    }

    fn cancel_edit(&mut self) -> Vec<QueueEffect> {
        let state = std::mem::take(&mut self.state);
        match state {
            QueueState::Editing { draft_stash, .. } => {
                self.state = QueueState::Idle;
                draft_stash
                    .map(|d| vec![QueueEffect::RestoreComposerDraft(d)])
                    .unwrap_or_default()
            }
            QueueState::EditingWhileMutating {
                draft_stash,
                attempt,
                op,
                started_at_ms,
                doubt_until_ms,
                ..
            } => {
                self.state = QueueState::Mutating {
                    attempt,
                    op,
                    started_at_ms,
                    doubt_until_ms,
                };
                draft_stash
                    .map(|d| vec![QueueEffect::RestoreComposerDraft(d)])
                    .unwrap_or_default()
            }
            other => {
                self.state = other;
                Vec::new()
            }
        }
    }

    fn on_mutation_succeeded(&mut self, attempt: Attempt) -> Vec<QueueEffect> {
        if !self.matches_in_flight_attempt(attempt) {
            return vec![QueueEffect::StaleAttemptIgnored { attempt }];
        }
        let op = self.clear_mutation_preserving_edit();
        let mut effects = Vec::new();
        if let Some(QueueMutationOp::Undo {
            prompt_id,
            original_text,
        }) = op
        {
            self.remove_item(&prompt_id);
            effects.push(QueueEffect::UndoConfirmedRestored {
                prompt_id,
                text: original_text.clone(),
            });
            effects.push(QueueEffect::RestoreComposerDraft(original_text));
        }
        effects.extend(self.flush_pending_edit_commit());
        effects
    }

    fn on_mutation_failed(
        &mut self,
        attempt: Attempt,
        network_ambiguous: bool,
        now_ms: u64,
        error: String,
    ) -> Vec<QueueEffect> {
        if !self.matches_in_flight_attempt(attempt) {
            return vec![QueueEffect::StaleAttemptIgnored { attempt }];
        }
        if network_ambiguous && self.is_undo_in_flight() {
            let until = now_ms.saturating_add(UNDO_DOUBT_MS);
            match &mut self.state {
                QueueState::Mutating { doubt_until_ms, .. }
                | QueueState::EditingWhileMutating { doubt_until_ms, .. } => {
                    *doubt_until_ms = Some(until);
                }
                _ => {}
            }
            return Vec::new();
        }
        let op = self.clear_mutation_preserving_edit();
        let mut effects = Vec::new();
        if let Some(failed_op) = op {
            effects.push(QueueEffect::MutationError {
                op: failed_op,
                error,
            });
        }
        effects.extend(self.flush_pending_edit_commit());
        effects
    }

    fn on_synced(
        &mut self,
        server_ids: &[String],
        delivered_ids: &[String],
        now_ms: u64,
    ) -> Vec<QueueEffect> {
        let server_set: HashSet<&str> = server_ids.iter().map(String::as_str).collect();
        let delivered_set: HashSet<&str> = delivered_ids.iter().map(String::as_str).collect();
        let mut effects = Vec::new();

        // 1. Reconcile any active Undo doubt window first.
        let doubt_info = match &self.state {
            QueueState::Mutating {
                op:
                    QueueMutationOp::Undo {
                        prompt_id,
                        original_text,
                    },
                doubt_until_ms: Some(until),
                ..
            }
            | QueueState::EditingWhileMutating {
                op:
                    QueueMutationOp::Undo {
                        prompt_id,
                        original_text,
                    },
                doubt_until_ms: Some(until),
                ..
            } => Some((prompt_id.clone(), original_text.clone(), *until)),
            _ => None,
        };

        let mut protected_id: Option<String> = None;
        if let Some((undo_id, original_text, doubt_until)) = doubt_info {
            if delivered_set.contains(undo_id.as_str()) {
                self.clear_mutation_preserving_edit();
                self.remove_item(&undo_id);
                effects.push(QueueEffect::UndoDeliveredNotice { prompt_id: undo_id });
                effects.extend(self.flush_pending_edit_commit());
            } else if !server_set.contains(undo_id.as_str()) {
                self.clear_mutation_preserving_edit();
                self.remove_item(&undo_id);
                effects.push(QueueEffect::UndoConfirmedRestored {
                    prompt_id: undo_id,
                    text: original_text.clone(),
                });
                effects.push(QueueEffect::RestoreComposerDraft(original_text));
                effects.extend(self.flush_pending_edit_commit());
            } else if now_ms >= doubt_until {
                let op = self.clear_mutation_preserving_edit();
                if let Some(op) = op {
                    effects.push(QueueEffect::MutationError {
                        op,
                        error: "undo doubt expired while prompt remained queued".to_string(),
                    });
                }
                effects.extend(self.flush_pending_edit_commit());
            } else {
                protected_id = Some(undo_id);
            }
        }

        // Also protect an in-flight Enqueue from premature GONE pruning.
        let enqueue_protected: Option<String> = match &self.state {
            QueueState::Mutating {
                op: QueueMutationOp::Enqueue { prompt },
                ..
            }
            | QueueState::EditingWhileMutating {
                op: QueueMutationOp::Enqueue { prompt },
                ..
            } => Some(prompt.id.clone()),
            _ => None,
        };

        // 2. Apply delivered removals and GONE_SECS = 30 absence grace in-place without temp HashSet clones.
        let missing_since_ms = &mut self.missing_since_ms;
        self.items.retain(|item| {
            if delivered_set.contains(item.id.as_str()) {
                missing_since_ms.remove(&item.id);
                false
            } else if server_set.contains(item.id.as_str())
                || protected_id.as_deref() == Some(item.id.as_str())
                || enqueue_protected.as_deref() == Some(item.id.as_str())
            {
                missing_since_ms.remove(&item.id);
                true
            } else {
                let since = *missing_since_ms.entry(item.id.clone()).or_insert(now_ms);
                if now_ms.saturating_sub(since) >= GONE_MS {
                    missing_since_ms.remove(&item.id);
                    false
                } else {
                    true
                }
            }
        });
        effects
    }

    fn on_tick(&mut self, now_ms: u64) -> Vec<QueueEffect> {
        let timed_out = match &self.state {
            QueueState::Mutating {
                attempt,
                started_at_ms,
                doubt_until_ms,
                ..
            }
            | QueueState::EditingWhileMutating {
                attempt,
                started_at_ms,
                doubt_until_ms,
                ..
            } => {
                let expired = match doubt_until_ms {
                    Some(until) => now_ms >= *until,
                    None => now_ms.saturating_sub(*started_at_ms) >= MUTATION_TIMEOUT_MS,
                };
                expired.then_some(*attempt)
            }
            _ => None,
        };

        let Some(attempt) = timed_out else {
            return Vec::new();
        };
        self.attempts.invalidate();
        let op = self.clear_mutation_preserving_edit();
        let mut effects = Vec::new();
        if let Some(op) = op {
            effects.push(QueueEffect::MutationTimedOut { attempt, op });
        }
        effects.extend(self.flush_pending_edit_commit());
        effects
    }

    fn apply_enqueue_local(&mut self, prompt: QueuedPrompt) {
        self.missing_since_ms.remove(&prompt.id);
        match prompt.delivery {
            Delivery::Queue => self.items.push(prompt),
            Delivery::QueueFirst | Delivery::Steer => self.items.insert(0, prompt),
        }
    }

    /// Reorders queued prompts in-place in `O(N + M)` using an intrusive-list `HashMap`
    /// and cycle-following permutation swaps (zero `QueuedPrompt` reallocations, preserving
    /// FIFO order for duplicate IDs and original relative order for unlisted items).
    fn apply_reorder_local(&mut self, ordered_ids: &[String]) {
        let len = self.items.len();
        if len <= 1 || ordered_ids.is_empty() {
            return;
        }
        let mut next_same_id = vec![usize::MAX; len];
        let mut id_heads: HashMap<&str, (usize, usize)> = HashMap::with_capacity(len);
        for (idx, item) in self.items.iter().enumerate() {
            if let Some(entry) = id_heads.get_mut(item.id.as_str()) {
                next_same_id[entry.1] = idx;
                entry.1 = idx;
            } else {
                id_heads.insert(item.id.as_str(), (idx, idx));
            }
        }

        let mut dest = vec![usize::MAX; len];
        let mut next_pos = 0usize;
        for id in ordered_ids {
            if let Some(entry) = id_heads.get_mut(id.as_str()) {
                let idx = entry.0;
                if idx != usize::MAX {
                    entry.0 = next_same_id[idx];
                    dest[idx] = next_pos;
                    next_pos += 1;
                }
            }
        }
        drop(id_heads);
        for slot in &mut dest {
            if *slot == usize::MAX {
                *slot = next_pos;
                next_pos += 1;
            }
        }

        // Apply permutation in-place via cycle-following swaps (< N swaps, zero reallocation).
        for i in 0..len {
            while dest[i] != i {
                let target = dest[i];
                self.items.swap(i, target);
                dest.swap(i, target);
            }
        }
    }

    fn apply_promote_local(&mut self, prompt_id: &str, delivery: Delivery) -> bool {
        let Some(pos) = self.items.iter().position(|p| p.id == prompt_id) else {
            return false;
        };
        let mut item = self.items.remove(pos);
        item.delivery = delivery;
        match delivery {
            Delivery::Queue => self.items.push(item),
            Delivery::QueueFirst | Delivery::Steer => self.items.insert(0, item),
        }
        true
    }

    fn remove_item(&mut self, prompt_id: &str) {
        self.items.retain(|p| p.id != prompt_id);
        self.missing_since_ms.remove(prompt_id);
        if matches!(&self.state, QueueState::Editing { prompt_id: editing, .. } if editing == prompt_id) {
            self.state = QueueState::Idle;
        }
    }

    fn matches_in_flight_attempt(&self, attempt: Attempt) -> bool {
        if self.attempts.is_stale(attempt) {
            return false;
        }
        matches!(
            self.state,
            QueueState::Mutating { attempt: cur, .. }
                | QueueState::EditingWhileMutating { attempt: cur, .. }
                if cur == attempt
        )
    }

    fn is_undo_in_flight(&self) -> bool {
        matches!(
            self.state,
            QueueState::Mutating {
                op: QueueMutationOp::Undo { .. },
                ..
            } | QueueState::EditingWhileMutating {
                op: QueueMutationOp::Undo { .. },
                ..
            }
        )
    }

    fn clear_mutation_preserving_edit(&mut self) -> Option<QueueMutationOp> {
        let state = std::mem::take(&mut self.state);
        match state {
            QueueState::Mutating { op, .. } => {
                self.state = QueueState::Idle;
                Some(op)
            }
            QueueState::EditingWhileMutating {
                prompt_id,
                draft_stash,
                edited_text,
                op,
                ..
            } => {
                self.state = QueueState::Editing {
                    prompt_id,
                    draft_stash,
                    edited_text,
                };
                Some(op)
            }
            other => {
                self.state = other;
                None
            }
        }
    }

    fn flush_pending_edit_commit(&mut self) -> Vec<QueueEffect> {
        let Some((prompt_id, new_text, now_ms)) = self.pending_edit_commit.take() else {
            return Vec::new();
        };
        if self.reverted || !self.items.iter().any(|p| p.id == prompt_id) {
            return Vec::new();
        }
        self.start_mutation(QueueMutationOp::Edit { prompt_id, new_text }, now_ms)
    }
}
