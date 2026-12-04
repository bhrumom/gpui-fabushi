//! Single-source-of-truth [`SessionRunState`] and prioritized [`LiveActivity`].
//!
//! Guarantees that contradictory tail labels cannot appear:
//! - Explicit activity precedence: `Preparing > WaitingUser > Retrying > Thinking
//!   > WaitingShell > WaitingScript > WaitingSubagents > Working`.
//! - Once in `Stopping`, late server activity updates cannot resurrect `Running`.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

/// Structured provider retry countdown metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryInfo {
    pub attempt: u32,
    pub retry_at_ms: u64,
    pub message: String,
}

/// Snapshot of runtime signals used to derive the single active [`LiveActivity`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSignals {
    pub preparing: bool,
    pub waiting_user: bool,
    pub retry: Option<RetryInfo>,
    pub thinking: bool,
    pub active_shells: usize,
    pub active_scripts: usize,
    pub active_subagents: usize,
}

/// Prioritized live activity displayed in the session turn tail and HUD.
///
/// Explicit precedence order (highest to lowest):
/// `Preparing > WaitingUser > Retrying > Thinking > WaitingShell > WaitingScript
/// > WaitingSubagents > Working`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LiveActivity {
    Preparing,
    WaitingUser,
    Retrying {
        attempt: u32,
        retry_at_ms: u64,
        message: String,
    },
    Thinking,
    WaitingShell {
        count: usize,
    },
    WaitingScript {
        count: usize,
    },
    WaitingSubagents {
        count: usize,
    },
    Working,
}

impl LiveActivity {
    /// Returns the explicit numeric priority rank (higher beats lower).
    #[inline]
    pub const fn rank(&self) -> u8 {
        match self {
            Self::Preparing => 7,
            Self::WaitingUser => 6,
            Self::Retrying { .. } => 5,
            Self::Thinking => 4,
            Self::WaitingShell { .. } => 3,
            Self::WaitingScript { .. } => 2,
            Self::WaitingSubagents { .. } => 1,
            Self::Working => 0,
        }
    }

    /// Returns `true` when the activity represents backgroundable blocking work.
    #[inline]
    pub const fn is_backgroundable(&self) -> bool {
        matches!(
            self,
            Self::WaitingShell { .. }
                | Self::WaitingScript { .. }
                | Self::WaitingSubagents { .. }
        )
    }
}

impl Ord for LiveActivity {
    fn cmp(&self, other: &Self) -> Ordering {
        match self.rank().cmp(&other.rank()) {
            Ordering::Equal => match (self, other) {
                (
                    Self::Retrying {
                        attempt: a1,
                        retry_at_ms: t1,
                        message: m1,
                    },
                    Self::Retrying {
                        attempt: a2,
                        retry_at_ms: t2,
                        message: m2,
                    },
                ) => a1.cmp(a2).then_with(|| t1.cmp(t2)).then_with(|| m1.cmp(m2)),
                (Self::WaitingShell { count: c1 }, Self::WaitingShell { count: c2 }) => c1.cmp(c2),
                (Self::WaitingScript { count: c1 }, Self::WaitingScript { count: c2 }) => {
                    c1.cmp(c2)
                }
                (Self::WaitingSubagents { count: c1 }, Self::WaitingSubagents { count: c2 }) => {
                    c1.cmp(c2)
                }
                _ => Ordering::Equal,
            },
            non_eq => non_eq,
        }
    }
}

impl PartialOrd for LiveActivity {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Derives the single highest-priority [`LiveActivity`] from raw runtime signals.
pub fn derive_live_activity(signals: &RunSignals) -> LiveActivity {
    if signals.preparing {
        return LiveActivity::Preparing;
    }
    if signals.waiting_user {
        return LiveActivity::WaitingUser;
    }
    if let Some(retry) = &signals.retry {
        return LiveActivity::Retrying {
            attempt: retry.attempt,
            retry_at_ms: retry.retry_at_ms,
            message: retry.message.clone(),
        };
    }
    if signals.thinking {
        return LiveActivity::Thinking;
    }
    if signals.active_shells > 0 {
        return LiveActivity::WaitingShell {
            count: signals.active_shells,
        };
    }
    if signals.active_scripts > 0 {
        return LiveActivity::WaitingScript {
            count: signals.active_scripts,
        };
    }
    if signals.active_subagents > 0 {
        return LiveActivity::WaitingSubagents {
            count: signals.active_subagents,
        };
    }
    LiveActivity::Working
}

/// Lifecycle events driving [`SessionRunState`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunEvent {
    TurnStarted { signals: RunSignals },
    ActivityUpdated { signals: RunSignals },
    StopRequested { now_ms: u64 },
    TurnFinished { interrupted: bool, now_ms: u64 },
    Reset,
}

/// Authoritative per-session execution state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionRunState {
    #[default]
    Idle,
    Running(LiveActivity),
    Stopping {
        since_ms: u64,
    },
    Interrupted {
        at_ms: u64,
    },
}

impl SessionRunState {
    /// Applies a pure state transition and returns `true` if the state changed.
    ///
    /// Once in [`SessionRunState::Stopping`], late `ActivityUpdated` packets are
    /// ignored so the tail never resurrects `Running(...)` until terminal
    /// [`RunEvent::TurnFinished`] or [`RunEvent::Reset`] arrives.
    pub fn transition(&mut self, event: RunEvent) -> bool {
        let next = match (&*self, event) {
            (_, RunEvent::Reset) => Self::Idle,
            (Self::Stopping { .. }, RunEvent::ActivityUpdated { .. }) => return false,
            (Self::Stopping { .. }, RunEvent::StopRequested { .. }) => return false,
            (Self::Stopping { .. }, RunEvent::TurnStarted { .. }) => return false,
            (
                Self::Idle | Self::Interrupted { .. } | Self::Running(_),
                RunEvent::TurnStarted { signals },
            ) => Self::Running(derive_live_activity(&signals)),
            (Self::Running(_), RunEvent::ActivityUpdated { signals }) => {
                Self::Running(derive_live_activity(&signals))
            }
            (Self::Idle | Self::Interrupted { .. }, RunEvent::ActivityUpdated { .. }) => {
                return false;
            }
            (Self::Running(_), RunEvent::StopRequested { now_ms }) => {
                Self::Stopping { since_ms: now_ms }
            }
            (Self::Idle | Self::Interrupted { .. }, RunEvent::StopRequested { .. }) => {
                return false;
            }
            (
                Self::Running(_) | Self::Stopping { .. },
                RunEvent::TurnFinished {
                    interrupted,
                    now_ms,
                },
            ) => {
                if interrupted {
                    Self::Interrupted { at_ms: now_ms }
                } else {
                    Self::Idle
                }
            }
            (Self::Idle | Self::Interrupted { .. }, RunEvent::TurnFinished { .. }) => {
                return false;
            }
        };

        if *self == next {
            false
        } else {
            *self = next;
            true
        }
    }

    /// Returns `true` while a turn is actively running or stopping.
    #[inline]
    pub const fn is_active(&self) -> bool {
        matches!(self, Self::Running(_) | Self::Stopping { .. })
    }

    /// Returns `true` when stop has been requested and we are awaiting terminal settlement.
    #[inline]
    pub const fn is_stopping(&self) -> bool {
        matches!(self, Self::Stopping { .. })
    }

    /// Returns the active [`LiveActivity`] iff currently `Running`.
    #[inline]
    pub const fn activity(&self) -> Option<&LiveActivity> {
        match self {
            Self::Running(activity) => Some(activity),
            _ => None,
        }
    }

    /// Returns `true` iff the user can detach blocking work to background (`Ctrl+B`).
    #[inline]
    pub const fn can_background(&self) -> bool {
        match self {
            Self::Running(activity) => activity.is_backgroundable(),
            _ => false,
        }
    }
}
