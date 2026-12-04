//! Monotonic `Attempt` fencing and typed `Ticket<K>` identifiers.
//!
//! Eliminates async reply races by tagging every outbound request with a
//! strictly increasing `u64` attempt number so stale replies from superseded
//! workflows are discarded deterministically.

use serde::{Deserialize, Serialize};

/// Monotonic attempt identifier issued by an [`AttemptCounter`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Attempt(pub u64);

impl Attempt {
    /// Sentinel value representing "no attempt issued yet".
    pub const ZERO: Self = Self(0);

    /// Returns the raw numeric identifier.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Returns `true` when this attempt was issued by a counter (`> 0`).
    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 > 0
    }
}

/// Strictly monotonic generator and verifier for [`Attempt`] tickets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptCounter {
    current: u64,
}

impl AttemptCounter {
    /// Creates a fresh counter starting at `Attempt::ZERO`.
    #[inline]
    pub const fn new() -> Self {
        Self { current: 0 }
    }

    /// Advances the counter and returns the newly minted [`Attempt`].
    #[allow(clippy::should_implement_trait)]
    #[inline]
    pub fn next(&mut self) -> Attempt {
        self.current = self.current.saturating_add(1);
        Attempt(self.current)
    }

    /// Returns the latest issued attempt (or [`Attempt::ZERO`] if none issued).
    #[inline]
    pub const fn current(&self) -> Attempt {
        Attempt(self.current)
    }

    /// Returns `true` iff `attempt` is non-zero and matches the latest issued attempt.
    #[inline]
    pub const fn is_current(&self, attempt: Attempt) -> bool {
        attempt.0 != 0 && attempt.0 == self.current
    }

    /// Returns `true` iff `attempt` is zero or superseded by a newer attempt.
    #[inline]
    pub const fn is_stale(&self, attempt: Attempt) -> bool {
        !self.is_current(attempt)
    }

    /// Advances the counter to invalidate any currently in-flight attempt
    /// without handing the new number to an outbound request.
    #[inline]
    pub fn invalidate(&mut self) -> Attempt {
        self.next()
    }
}

/// Typed request correlation ticket bound to a session and monotonic [`Attempt`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Ticket<K> {
    pub kind: K,
    pub session_id: String,
    pub attempt: Attempt,
}

impl<K> Ticket<K> {
    /// Constructs a new ticket for `kind`, `session_id`, and `attempt`.
    pub fn new(kind: K, session_id: impl Into<String>, attempt: Attempt) -> Self {
        Self {
            kind,
            session_id: session_id.into(),
            attempt,
        }
    }

    /// Returns `true` iff this ticket's attempt is still current and matches `session_id`.
    pub fn is_current_for(&self, counter: &AttemptCounter, session_id: &str) -> bool {
        self.session_id == session_id && counter.is_current(self.attempt)
    }
}
