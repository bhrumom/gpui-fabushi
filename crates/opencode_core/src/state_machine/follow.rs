//! Scroll-follow and disclosure-anchoring state machine (`FollowMachine`).
//!
//! Eliminates scroll jumps when expanding or collapsing tool/reasoning cards
//! above the fold and reveals the "Jump to latest" pill strictly when scrolled
//! more than one viewport screen away from the bottom.

use serde::{Deserialize, Serialize};

/// Distance threshold (in viewport heights) before showing "Jump to latest".
pub const JUMP_TO_LATEST_THRESHOLD_SCREENS: f32 = 1.0;

/// Explicit timeline scroll-tracking state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FollowState {
    #[default]
    Following,
    Detached {
        far: bool,
    },
    Anchored {
        key: String,
        far: bool,
    },
}

/// Inputs driving [`FollowMachine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FollowEvent {
    UserScrolled {
        at_bottom: bool,
        screens_from_bottom: f32,
    },
    DisclosureToggled {
        key: String,
        at_bottom: bool,
        screens_from_bottom: f32,
    },
    ContentAppended {
        screens_from_bottom: f32,
    },
    ViewportResized {
        preserve_key: Option<String>,
    },
    JumpToLatest,
}

/// Scroll side-effect requested by [`FollowMachine::step`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FollowEffect {
    ScrollToBottom,
    KeepAnchorOnScreen(String),
    None,
}

/// Pure scroll-follow and anchor state machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowMachine {
    state: FollowState,
}

impl FollowMachine {
    /// Creates a new machine initially following the bottom of the transcript.
    #[inline]
    pub const fn new() -> Self {
        Self {
            state: FollowState::Following,
        }
    }

    /// Returns the current [`FollowState`].
    #[inline]
    pub const fn state(&self) -> &FollowState {
        &self.state
    }

    /// Returns `true` iff currently attached to the live bottom edge.
    #[inline]
    pub const fn is_following(&self) -> bool {
        matches!(self.state, FollowState::Following)
    }

    /// Returns `true` ONLY when detached or anchored AND `far == true`
    /// (`screens_from_bottom > 1.0`).
    #[inline]
    pub const fn show_jump_to_latest(&self) -> bool {
        matches!(
            self.state,
            FollowState::Detached { far: true } | FollowState::Anchored { far: true, .. }
        )
    }

    /// Transitions state in response to `event` and returns the required scroll effect.
    pub fn step(&mut self, event: FollowEvent) -> FollowEffect {
        match event {
            FollowEvent::UserScrolled {
                at_bottom,
                screens_from_bottom,
            } => {
                if at_bottom {
                    self.state = FollowState::Following;
                } else {
                    self.state = FollowState::Detached {
                        far: is_far(screens_from_bottom),
                    };
                }
                FollowEffect::None
            }
            FollowEvent::DisclosureToggled {
                key,
                at_bottom,
                screens_from_bottom,
            } => {
                if at_bottom {
                    self.state = FollowState::Following;
                    FollowEffect::ScrollToBottom
                } else {
                    self.state = FollowState::Anchored {
                        key: key.clone(),
                        far: is_far(screens_from_bottom),
                    };
                    FollowEffect::KeepAnchorOnScreen(key)
                }
            }
            FollowEvent::ContentAppended {
                screens_from_bottom,
            } => match &mut self.state {
                FollowState::Following => FollowEffect::ScrollToBottom,
                FollowState::Detached { far } => {
                    *far = is_far(screens_from_bottom);
                    FollowEffect::None
                }
                FollowState::Anchored { key, far } => {
                    *far = is_far(screens_from_bottom);
                    FollowEffect::KeepAnchorOnScreen(key.clone())
                }
            },
            FollowEvent::ViewportResized { preserve_key } => match &mut self.state {
                FollowState::Following => FollowEffect::ScrollToBottom,
                FollowState::Anchored { key, .. } => {
                    if let Some(new_key) = preserve_key {
                        *key = new_key;
                    }
                    FollowEffect::KeepAnchorOnScreen(key.clone())
                }
                FollowState::Detached { far } => {
                    if let Some(key) = preserve_key {
                        let far_val = *far;
                        self.state = FollowState::Anchored {
                            key: key.clone(),
                            far: far_val,
                        };
                        FollowEffect::KeepAnchorOnScreen(key)
                    } else {
                        FollowEffect::None
                    }
                }
            },
            FollowEvent::JumpToLatest => {
                self.state = FollowState::Following;
                FollowEffect::ScrollToBottom
            }
        }
    }
}

#[inline]
fn is_far(screens_from_bottom: f32) -> bool {
    screens_from_bottom.is_finite() && screens_from_bottom > JUMP_TO_LATEST_THRESHOLD_SCREENS
}
