//! Standardized modal and sheet sizing presets (`DialogSize`).

use serde::{Deserialize, Serialize};

/// Canonical dialog dimensions matching OpenCode-Rune's enforced UI presets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DialogSize {
    #[default]
    Normal,
    Tall,
    Large,
    XLarge,
    Fullscreen,
}

impl DialogSize {
    /// Returns `Some((width_px, height_px))` for bounded presets, or `None` for
    /// [`DialogSize::Fullscreen`] (which fills the viewport).
    #[inline]
    pub const fn dimensions(self) -> Option<(u32, u32)> {
        match self {
            Self::Normal => Some((480, 368)),
            Self::Tall => Some((480, 600)),
            Self::Large => Some((680, 600)),
            Self::XLarge => Some((880, 680)),
            Self::Fullscreen => None,
        }
    }

    /// Returns the preset width in logical pixels, or `None` when fullscreen.
    #[inline]
    pub const fn width(self) -> Option<u32> {
        match self.dimensions() {
            Some((w, _)) => Some(w),
            None => None,
        }
    }

    /// Returns the preset height in logical pixels, or `None` when fullscreen.
    #[inline]
    pub const fn height(self) -> Option<u32> {
        match self.dimensions() {
            Some((_, h)) => Some(h),
            None => None,
        }
    }

    /// Returns `true` iff this preset fills the entire viewport.
    #[inline]
    pub const fn is_fullscreen(self) -> bool {
        matches!(self, Self::Fullscreen)
    }
}
