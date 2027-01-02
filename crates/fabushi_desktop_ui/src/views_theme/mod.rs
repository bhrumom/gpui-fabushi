//! Unified Fabushi lazy multi-theme registry (`OC-F35`).
//!
//! Bridges cleanly with `crate::theme::TdesktopThemePalette` so there is ONE
//! single theme system across the entire desktop app:
//! - Preserves default `light` (`Day`) and `dark` (`Night`) palettes byte-for-byte
//! - Lazily deserializes expanded presets (`Fabushi Obsidian`, `Fabushi Paper`,
//!   `Nord Frost`, `Tokyo Night`, `Solarized Light`) on first use via `OnceLock`
//! - Provides WCAG AAA `HighContrast` dark & light presets
//! - Rejects corrupt or invalid custom theme JSON with clean default fallback.

pub mod presets;
pub mod registry;

pub use presets::{
    ThemeParseError, ThemePreset, ThemePresetMeta, ThemeTokenOverrides, ThemeVariant, default_dark,
    default_light, load_theme_or_default, parse_theme_json,
};
pub use registry::{ThemeRegistry, global_theme_registry};
