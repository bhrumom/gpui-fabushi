//! Free-tier quota cooldown (`FreeLimitMachine`) and periodic quiet memory
//! reclamation (`MemorySweepMachine`) with zero idle timer wakes.

use serde::{Deserialize, Serialize};

/// Maximum clamped free-limit retry-after horizon (45 days in milliseconds).
pub const MAX_RETRY_AFTER_MS: u64 = 45 * 24 * 60 * 60 * 1000;

/// Fallback free-limit retry-after horizon when server omits or zeros `retry_after_ms` (1 hour).
pub const FALLBACK_RETRY_AFTER_MS: u64 = 60 * 60 * 1000;

/// Quiet memory reclamation cadence while animations/streaming are active (30 seconds).
pub const SWEEP_INTERVAL_SECS: u64 = 30;

/// Quiet memory reclamation cadence in milliseconds.
pub const SWEEP_INTERVAL_MS: u64 = SWEEP_INTERVAL_SECS * 1000;

/// State of the composer free-tier limit gate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FreeLimitState {
    #[default]
    Clear,
    Limited {
        expires_at_ms: u64,
        reason: Option<String>,
    },
}

/// Events driving [`FreeLimitMachine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FreeLimitEvent {
    HitFreeLimit {
        now_ms: u64,
        retry_after_ms: Option<u64>,
        reason: Option<String>,
    },
    Hydrate {
        persisted_expires_at_ms: u64,
        now_ms: u64,
        reason: Option<String>,
    },
    PaidProviderConnected,
    Tick {
        now_ms: u64,
    },
    Clear,
}

/// Side-effects emitted by [`FreeLimitMachine::step`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FreeLimitEffect {
    PersistExpiry(Option<u64>),
    ScheduleWake(u64),
    CancelWake,
}

/// Persisted free-tier cooldown machine guaranteeing zero idle timer wakes when clear.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreeLimitMachine {
    state: FreeLimitState,
}

impl FreeLimitMachine {
    /// Creates an initially clear [`FreeLimitMachine`].
    #[inline]
    pub const fn new() -> Self {
        Self {
            state: FreeLimitState::Clear,
        }
    }

    /// Clamps `retry_after_ms` to `(0, 45d]` using a `1h` fallback when `None` or `Some(0)`.
    #[inline]
    pub const fn clamp_retry_after_ms(retry_after_ms: Option<u64>) -> u64 {
        match retry_after_ms {
            None | Some(0) => FALLBACK_RETRY_AFTER_MS,
            Some(ms) if ms > MAX_RETRY_AFTER_MS => MAX_RETRY_AFTER_MS,
            Some(ms) => ms,
        }
    }

    /// Returns the current [`FreeLimitState`].
    #[inline]
    pub const fn state(&self) -> &FreeLimitState {
        &self.state
    }

    /// Returns `true` while the composer is gated by a free-tier limit.
    #[inline]
    pub const fn is_limited(&self) -> bool {
        matches!(self.state, FreeLimitState::Limited { .. })
    }

    /// Returns `Some(expires_at_ms)` ONLY while `Limited`, and `None` when `Clear`
    /// so no idle timers are ever scheduled.
    #[inline]
    pub const fn next_wake_at_ms(&self) -> Option<u64> {
        match self.state {
            FreeLimitState::Limited { expires_at_ms, .. } => Some(expires_at_ms),
            FreeLimitState::Clear => None,
        }
    }

    /// Returns the persisted expiry timestamp when `Limited`, or `None` when `Clear`.
    #[inline]
    pub const fn persisted_expires_at_ms(&self) -> Option<u64> {
        self.next_wake_at_ms()
    }

    /// Returns remaining milliseconds until expiry, or `None` if clear/expired.
    #[inline]
    pub const fn remaining_ms(&self, now_ms: u64) -> Option<u64> {
        match self.state {
            FreeLimitState::Limited { expires_at_ms, .. } if expires_at_ms > now_ms => {
                Some(expires_at_ms - now_ms)
            }
            _ => None,
        }
    }

    /// Pure state transition returning persistence and wake-timer effects.
    pub fn step(&mut self, event: FreeLimitEvent) -> Vec<FreeLimitEffect> {
        match event {
            FreeLimitEvent::HitFreeLimit {
                now_ms,
                retry_after_ms,
                reason,
            } => {
                let clamped = Self::clamp_retry_after_ms(retry_after_ms);
                let expires_at_ms = now_ms.saturating_add(clamped);
                self.state = FreeLimitState::Limited {
                    expires_at_ms,
                    reason,
                };
                vec![
                    FreeLimitEffect::PersistExpiry(Some(expires_at_ms)),
                    FreeLimitEffect::ScheduleWake(expires_at_ms),
                ]
            }
            FreeLimitEvent::Hydrate {
                persisted_expires_at_ms,
                now_ms,
                reason,
            } => {
                if persisted_expires_at_ms <= now_ms {
                    self.state = FreeLimitState::Clear;
                    return vec![
                        FreeLimitEffect::PersistExpiry(None),
                        FreeLimitEffect::CancelWake,
                    ];
                }
                let max_expiry = now_ms.saturating_add(MAX_RETRY_AFTER_MS);
                let capped = persisted_expires_at_ms.min(max_expiry);
                self.state = FreeLimitState::Limited {
                    expires_at_ms: capped,
                    reason,
                };
                let mut effects = Vec::with_capacity(2);
                if capped != persisted_expires_at_ms {
                    effects.push(FreeLimitEffect::PersistExpiry(Some(capped)));
                }
                effects.push(FreeLimitEffect::ScheduleWake(capped));
                effects
            }
            FreeLimitEvent::PaidProviderConnected | FreeLimitEvent::Clear => {
                if matches!(self.state, FreeLimitState::Limited { .. }) {
                    self.state = FreeLimitState::Clear;
                    vec![
                        FreeLimitEffect::PersistExpiry(None),
                        FreeLimitEffect::CancelWake,
                    ]
                } else {
                    Vec::new()
                }
            }
            FreeLimitEvent::Tick { now_ms } => match self.state {
                FreeLimitState::Limited { expires_at_ms, .. } if now_ms >= expires_at_ms => {
                    self.state = FreeLimitState::Clear;
                    vec![
                        FreeLimitEffect::PersistExpiry(None),
                        FreeLimitEffect::CancelWake,
                    ]
                }
                _ => Vec::new(),
            },
        }
    }
}

/// Activity state of [`MemorySweepMachine`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemorySweepState {
    #[default]
    Rested,
    Active {
        next_sweep_at_ms: u64,
    },
}

/// Events driving [`MemorySweepMachine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemorySweepEvent {
    ActivityStarted { now_ms: u64 },
    ActivityStopped { settle_reclaim: bool },
    Tick { now_ms: u64 },
    TabSwitched,
}

/// Side-effect returned by [`MemorySweepMachine::step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemorySweepEffect {
    ReclaimQuiet,
    None,
}

/// Quiet 30-second periodic memory sweeper that stops waking once rested.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySweepMachine {
    state: MemorySweepState,
}

impl MemorySweepMachine {
    /// Creates a new sweeper initially in [`MemorySweepState::Rested`].
    #[inline]
    pub const fn new() -> Self {
        Self {
            state: MemorySweepState::Rested,
        }
    }

    /// Returns the current [`MemorySweepState`].
    #[inline]
    pub const fn state(&self) -> &MemorySweepState {
        &self.state
    }

    /// Returns `Some(next_sweep_at_ms)` while active, or `None` when rested
    /// (zero idle wakes).
    #[inline]
    pub const fn next_wake_at_ms(&self) -> Option<u64> {
        match self.state {
            MemorySweepState::Active { next_sweep_at_ms } => Some(next_sweep_at_ms),
            MemorySweepState::Rested => None,
        }
    }

    /// Advances the sweep state machine and returns whether quiet reclamation should run.
    pub fn step(&mut self, event: MemorySweepEvent) -> MemorySweepEffect {
        match event {
            MemorySweepEvent::ActivityStarted { now_ms } => {
                if matches!(self.state, MemorySweepState::Rested) {
                    self.state = MemorySweepState::Active {
                        next_sweep_at_ms: now_ms.saturating_add(SWEEP_INTERVAL_MS),
                    };
                }
                MemorySweepEffect::None
            }
            MemorySweepEvent::Tick { now_ms } => match self.state {
                MemorySweepState::Active { next_sweep_at_ms } if now_ms >= next_sweep_at_ms => {
                    self.state = MemorySweepState::Active {
                        next_sweep_at_ms: now_ms.saturating_add(SWEEP_INTERVAL_MS),
                    };
                    MemorySweepEffect::ReclaimQuiet
                }
                _ => MemorySweepEffect::None,
            },
            MemorySweepEvent::ActivityStopped { settle_reclaim } => {
                let was_active = matches!(self.state, MemorySweepState::Active { .. });
                self.state = MemorySweepState::Rested;
                if settle_reclaim && was_active {
                    MemorySweepEffect::ReclaimQuiet
                } else {
                    MemorySweepEffect::None
                }
            }
            MemorySweepEvent::TabSwitched => MemorySweepEffect::ReclaimQuiet,
        }
    }
}
