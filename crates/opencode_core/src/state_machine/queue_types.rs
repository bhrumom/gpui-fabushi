//! Data types and constants for [`QueueMachine`](super::queue::QueueMachine).

use serde::{Deserialize, Serialize};

use super::attempt::Attempt;

/// Window during which an ambiguous undo reply reconciles against `Synced` events.
pub const UNDO_DOUBT_SECS: u64 = 60;
/// Grace window before pruning a local queued item absent from server snapshots.
pub const GONE_SECS: u64 = 30;
/// Hard timeout for any in-flight queue mutation RPC.
pub const MUTATION_TIMEOUT_SECS: u64 = 60;

/// Delivery mode for prompts submitted while a session turn is running.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Delivery {
    #[default]
    Queue,
    QueueFirst,
    Steer,
}

/// Prompt entry queued for delivery to the active session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedPrompt {
    pub id: String,
    pub text: String,
    pub delivery: Delivery,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub enqueued_at_ms: u64,
}

/// Outbound queue mutation operation tagged with a monotonic [`Attempt`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueueMutationOp {
    Enqueue {
        prompt: QueuedPrompt,
    },
    Reorder {
        ordered_ids: Vec<String>,
    },
    Edit {
        prompt_id: String,
        new_text: String,
    },
    Undo {
        prompt_id: String,
        original_text: String,
    },
    Promote {
        prompt_id: String,
        delivery: Delivery,
    },
}

/// Explicit algebraic state of [`QueueMachine`](super::queue::QueueMachine).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueueState {
    #[default]
    Idle,
    Editing {
        prompt_id: String,
        draft_stash: Option<String>,
        edited_text: String,
    },
    Mutating {
        attempt: Attempt,
        op: QueueMutationOp,
        started_at_ms: u64,
        doubt_until_ms: Option<u64>,
    },
    EditingWhileMutating {
        prompt_id: String,
        draft_stash: Option<String>,
        edited_text: String,
        attempt: Attempt,
        op: QueueMutationOp,
        started_at_ms: u64,
        doubt_until_ms: Option<u64>,
    },
}

/// Events driving [`QueueMachine::step`](super::queue::QueueMachine::step).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueueEvent {
    SetReverted(bool),
    Enqueue {
        prompt: QueuedPrompt,
        now_ms: u64,
    },
    Reorder {
        ordered_ids: Vec<String>,
        now_ms: u64,
    },
    Promote {
        prompt_id: String,
        delivery: Delivery,
        now_ms: u64,
    },
    BeginEdit {
        prompt_id: String,
        composer_draft: Option<String>,
    },
    UpdateEditText {
        text: String,
    },
    CommitEdit {
        now_ms: u64,
    },
    CancelEdit,
    Undo {
        prompt_id: String,
        now_ms: u64,
    },
    MutationSucceeded {
        attempt: Attempt,
    },
    MutationFailed {
        attempt: Attempt,
        network_ambiguous: bool,
        now_ms: u64,
        error: String,
    },
    Synced {
        server_ids: Vec<String>,
        delivered_ids: Vec<String>,
        now_ms: u64,
    },
    Tick {
        now_ms: u64,
    },
}

/// Side-effects emitted by [`QueueMachine::step`](super::queue::QueueMachine::step).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueueEffect {
    SendMutation {
        attempt: Attempt,
        op: QueueMutationOp,
    },
    LoadEditorText(String),
    RestoreComposerDraft(String),
    BlockedByRevert {
        action: String,
    },
    StaleAttemptIgnored {
        attempt: Attempt,
    },
    MutationTimedOut {
        attempt: Attempt,
        op: QueueMutationOp,
    },
    MutationError {
        op: QueueMutationOp,
        error: String,
    },
    UndoDeliveredNotice {
        prompt_id: String,
    },
    UndoConfirmedRestored {
        prompt_id: String,
        text: String,
    },
}
