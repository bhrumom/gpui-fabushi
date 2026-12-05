//! Pure-Rust theme transition descriptors (`sweepTheme` 1200ms & `beam` 1400ms),
//! decoupled from `gpui::Point<Pixels>` via plain `(f32, f32)` coordinates.

use serde::{Deserialize, Serialize};

use super::tokens::OpenBotColorScheme;

pub const SWEEP_MS: u32 = 1200;
pub const BEAM_MS: u32 = 1400;

/// Kind of theme/server transition (`"sweep_theme" | "beam" | "instant"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeTransitionKind {
    #[default]
    SweepTheme,
    Beam,
    Instant,
}

impl ThemeTransitionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SweepTheme => "sweep_theme",
            Self::Beam => "beam",
            Self::Instant => "instant",
        }
    }
}

/// Deterministic descriptor for a theme sweep or server-switch beam transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeTransitionSpec {
    pub kind: ThemeTransitionKind,
    pub duration_ms: u32,
    pub down: bool,
    pub reduced_motion: bool,
}

impl ThemeTransitionSpec {
    /// Builds a `sweepTheme` spec (`1200ms` normal, `0ms` `Instant` under `reduced_motion`).
    pub fn sweep_theme(
        before: OpenBotColorScheme,
        after: OpenBotColorScheme,
        reduced_motion: bool,
    ) -> Self {
        let down = before == OpenBotColorScheme::Dark && after == OpenBotColorScheme::Light;
        if reduced_motion {
            Self {
                kind: ThemeTransitionKind::Instant,
                duration_ms: 0,
                down,
                reduced_motion: true,
            }
        } else {
            Self {
                kind: ThemeTransitionKind::SweepTheme,
                duration_ms: SWEEP_MS,
                down,
                reduced_motion: false,
            }
        }
    }

    /// Builds a server-switch `beam` spec (`1400ms` normal, `0ms` `Instant` under `reduced_motion`).
    pub fn beam(origin: (f32, f32), direction_out: bool, reduced_motion: bool) -> Self {
        let _ = origin;
        if reduced_motion {
            Self {
                kind: ThemeTransitionKind::Instant,
                duration_ms: 0,
                down: !direction_out,
                reduced_motion: true,
            }
        } else {
            Self {
                kind: ThemeTransitionKind::Beam,
                duration_ms: BEAM_MS,
                down: !direction_out,
                reduced_motion: false,
            }
        }
    }
}
