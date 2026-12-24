//! `opencode_core`: Pure-Rust, `#![forbid(unsafe_code)]` architectural core
//! absorbed from `anomalyco/opencode-rune` (`OC-F03`..`OC-F07`).
//!
//! Provides:
//! - [`state_machine`]: Monotonic [`Attempt`] / [`Ticket`] fencing, [`QueueMachine`],
//!   [`SessionRunState`] / [`LiveActivity`], [`FollowMachine`], [`FreeLimitMachine`],
//!   [`ConnectMachine`], and [`MemorySweepMachine`].
//! - [`kernel`]: Kahn-toposorted [`OverlayStack`], [`CommandRegistry`], per-OS
//!   [`Keymap`], [`DialogSize`], [`PriorityWriteRouter`], and [`WireError`].
//! - [`streaming`]: EMA leaky-bucket [`LineReveal`] + [`snap_stream_slice`],
//!   [`CodeModeFlattener`], and [`TurnTpsCalculator`].
//! - [`draft_journal`]: Crash-safe coalesced [`DraftJournal`] and
//!   [`enforce_owner_only_0600`] SQLite sidecar hygiene.

#![forbid(unsafe_code)]

pub mod draft_journal;
pub mod kernel;
pub mod state_machine;
pub mod streaming;

#[cfg(test)]
mod perf_proof_tests;

pub use draft_journal::{
    DEFAULT_COALESCE_MS, DraftEntry, DraftJournal, DraftJournalError, FlushReason,
    enforce_owner_only_0600,
};
pub use kernel::{
    CommandEntry, CommandMatch, CommandRegistry, CompiledOverlayStack, DialogSize, EscapeBand,
    HostOs, KeyBand, KeyBind, KeyChord, KeyCode, Keymap, KeymapError, Modifiers, OutboxEntry,
    OutboxStatus, OverlayGraphError, OverlaySpec, OverlayStack, PriorityWriteRouter, RoutedWrite,
    VisualLayer, WireError, WireKind, WriteLane, classify_http_response, fuzzy_score,
};
pub use state_machine::{
    Attempt, AttemptCounter, ConnectEffect, ConnectEvent, ConnectMachine, ConnectState, Delivery,
    FALLBACK_RETRY_AFTER_MS, FollowEffect, FollowEvent, FollowMachine, FollowState,
    FreeLimitEffect, FreeLimitEvent, FreeLimitMachine, FreeLimitState, GONE_SECS,
    JUMP_TO_LATEST_THRESHOLD_SCREENS, LiveActivity, MAX_RETRY_AFTER_MS, MUTATION_TIMEOUT_SECS,
    MemorySweepEffect, MemorySweepEvent, MemorySweepMachine, MemorySweepState, QueueEffect,
    QueueEvent, QueueMachine, QueueMutationOp, QueueState, QueuedPrompt, RetryInfo, RunEvent,
    RunSignals, SWEEP_INTERVAL_MS, SWEEP_INTERVAL_SECS, SessionRunState, Ticket, UNDO_DOUBT_SECS,
    derive_live_activity,
};
pub use streaming::{
    CodeModeFlattener, CollapsedToolRow, DEFAULT_END_DRAIN_MS, ExecuteScriptPart,
    FLATTEN_THRESHOLD, FlattenedExecute, InnerToolCall, InnerToolStatus, LineReveal,
    LineRevealConfig, MAX_REFRESH_HZ, MIN_REFRESH_HZ, StepTiming, TurnTpsCalculator,
    snap_stream_slice,
};

pub mod fast_index;
