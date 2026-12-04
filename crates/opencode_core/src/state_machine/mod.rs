//! Explicit pure algebraic state machines and monotonic `Attempt` fencing (`OC-F03`).

pub mod attempt;
pub mod connect;
pub mod follow;
pub mod limits;
pub mod queue;
pub mod queue_types;
pub mod run_state;

pub use attempt::{Attempt, AttemptCounter, Ticket};
pub use connect::{ConnectEffect, ConnectEvent, ConnectMachine, ConnectState};
pub use follow::{
    FollowEffect, FollowEvent, FollowMachine, FollowState, JUMP_TO_LATEST_THRESHOLD_SCREENS,
};
pub use limits::{
    FALLBACK_RETRY_AFTER_MS, FreeLimitEffect, FreeLimitEvent, FreeLimitMachine, FreeLimitState,
    MAX_RETRY_AFTER_MS, MemorySweepEffect, MemorySweepEvent, MemorySweepMachine, MemorySweepState,
    SWEEP_INTERVAL_MS, SWEEP_INTERVAL_SECS,
};
pub use queue::{
    Delivery, GONE_SECS, MUTATION_TIMEOUT_SECS, QueueEffect, QueueEvent, QueueMachine,
    QueueMutationOp, QueueState, QueuedPrompt, UNDO_DOUBT_SECS,
};
pub use run_state::{
    LiveActivity, RetryInfo, RunEvent, RunSignals, SessionRunState, derive_live_activity,
};
