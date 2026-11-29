//! Explicit per-tab residency state machine (`Active`, `Hidden`, `Frozen`, `Hibernated`, `Waking`)
//! matching OpenCode (`residency.rs`).

use std::time::Instant;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TabResidency {
    #[default]
    Active,
    Hidden { since: Instant },
    Frozen { since: Instant },
    Hibernated { since: Instant },
    Waking,
}

impl TabResidency {
    pub fn is_hibernated(self) -> bool {
        matches!(self, Self::Hibernated { .. })
    }

    pub fn is_frozen(self) -> bool {
        matches!(self, Self::Frozen { .. })
    }

    pub fn is_waking(self) -> bool {
        matches!(self, Self::Waking)
    }

    pub fn hidden_since(self) -> Option<Instant> {
        match self {
            Self::Hidden { since } => Some(since),
            _ => None,
        }
    }

    pub fn inactive_since(self) -> Option<Instant> {
        match self {
            Self::Hidden { since } | Self::Frozen { since } => Some(since),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidencyEvent {
    BecameAwake,
    BecameHidden { now: Instant },
    SetFrozen { frozen: bool, now: Instant },
    Hibernate { now: Instant },
    BeginWake,
    WakeFailed { now: Instant },
    EngineConfirmed { awake: bool, now: Instant },
    EngineReset { has_engine_tab: bool, awake: bool, now: Instant },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResidencyEffects {
    pub send_freeze: Option<bool>,
    pub send_hibernate: bool,
}

pub fn step_residency(state: &mut TabResidency, event: ResidencyEvent) -> ResidencyEffects {
    match (*state, event) {
        (TabResidency::Hidden { .. } | TabResidency::Frozen { .. }, ResidencyEvent::BecameAwake) => {
            *state = TabResidency::Active;
            ResidencyEffects::default()
        }
        (TabResidency::Active, ResidencyEvent::BecameHidden { now }) => {
            *state = TabResidency::Hidden { since: now };
            ResidencyEffects::default()
        }
        (TabResidency::Hidden { since }, ResidencyEvent::SetFrozen { frozen: true, .. }) => {
            *state = TabResidency::Frozen { since };
            ResidencyEffects { send_freeze: Some(true), send_hibernate: false }
        }
        (TabResidency::Frozen { .. }, ResidencyEvent::SetFrozen { frozen: false, now }) => {
            *state = TabResidency::Hidden { since: now };
            ResidencyEffects { send_freeze: Some(false), send_hibernate: false }
        }
        (
            TabResidency::Hidden { .. } | TabResidency::Frozen { .. } | TabResidency::Waking,
            ResidencyEvent::Hibernate { now },
        ) => {
            *state = TabResidency::Hibernated { since: now };
            ResidencyEffects { send_freeze: None, send_hibernate: true }
        }
        (TabResidency::Hibernated { .. }, ResidencyEvent::BeginWake) => {
            *state = TabResidency::Waking;
            ResidencyEffects::default()
        }
        (TabResidency::Waking, ResidencyEvent::WakeFailed { now }) => {
            *state = TabResidency::Hibernated { since: now };
            ResidencyEffects::default()
        }
        (TabResidency::Waking, ResidencyEvent::EngineConfirmed { awake, now }) => {
            *state = if awake {
                TabResidency::Active
            } else {
                TabResidency::Hidden { since: now }
            };
            ResidencyEffects::default()
        }
        (
            TabResidency::Frozen { .. },
            ResidencyEvent::EngineReset { has_engine_tab: true, awake, now },
        ) => {
            *state = if awake {
                TabResidency::Active
            } else {
                TabResidency::Hidden { since: now }
            };
            ResidencyEffects::default()
        }
        _ => ResidencyEffects::default(),
    }
}
