//! Lazy multi-theme registry (`OC-F35`).
//!
//! Each built-in preset is stored as a static JSON payload and parsed lazily via
//! [`OnceLock`] only when requested, keeping startup overhead near zero while
//! guaranteeing fault-tolerant fallback to default light/dark themes on any
//! missing or corrupt custom theme JSON.

use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::theme::presets::{
    BUILTIN_THEME_SOURCES, BuiltinThemeSource, ThemeParseError, ThemePreset, ThemePresetMeta,
    ThemeVariant, default_dark, default_light, load_theme_or_default, parse_theme_json,
};
use std::collections::BTreeMap;
use std::sync::OnceLock;

struct LazyThemeSlot {
    source: &'static BuiltinThemeSource,
    parsed: OnceLock<ThemePreset>,
}

impl LazyThemeSlot {
    const fn new(source: &'static BuiltinThemeSource) -> Self {
        Self {
            source,
            parsed: OnceLock::new(),
        }
    }

    fn get_or_load(&self) -> &ThemePreset {
        self.parsed.get_or_init(|| {
            let prefer_dark = self.source.meta.variant.is_dark();
            load_theme_or_default(self.source.json, prefer_dark)
        })
    }

    fn is_loaded(&self) -> bool {
        self.parsed.get().is_some()
    }
}

/// Process-wide lazy multi-theme registry bridging into [`TdesktopThemePalette`].
pub struct ThemeRegistry {
    builtin_slots: Vec<LazyThemeSlot>,
    custom_presets: BTreeMap<String, ThemePreset>,
}

impl Default for ThemeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ThemeRegistry {
    /// Creates a fresh lazy registry where zero built-in JSON blobs are parsed eagerly.
    pub fn new() -> Self {
        let builtin_slots = BUILTIN_THEME_SOURCES
            .iter()
            .map(LazyThemeSlot::new)
            .collect();
        Self {
            builtin_slots,
            custom_presets: BTreeMap::new(),
        }
    }

    /// Maps a base [`TdesktopThemeMode`] to its canonical registry preset ID.
    pub const fn preset_id_for_mode(mode: TdesktopThemeMode) -> &'static str {
        match mode {
            TdesktopThemeMode::Night => "dark",
            TdesktopThemeMode::Tinted => "tinted",
            TdesktopThemeMode::Day => "light",
            TdesktopThemeMode::Classic => "classic",
        }
    }

    /// Lists lightweight metadata for all built-in themes without parsing unused JSON blobs.
    pub fn list_builtin_meta(&self) -> Vec<ThemePresetMeta> {
        self.builtin_slots
            .iter()
            .map(|slot| slot.source.meta)
            .collect()
    }

    /// Lists all high-contrast accessibility theme descriptors.
    pub fn high_contrast_presets(&self) -> Vec<ThemePresetMeta> {
        self.builtin_slots
            .iter()
            .filter(|slot| slot.source.meta.high_contrast)
            .map(|slot| slot.source.meta)
            .collect()
    }

    /// Returns the number of built-in themes whose JSON payload has actually been loaded.
    pub fn loaded_builtin_count(&self) -> usize {
        self.builtin_slots
            .iter()
            .filter(|slot| slot.is_loaded())
            .count()
    }

    /// Looks up a theme preset by ID (case-insensitive), lazily loading it on first use.
    pub fn get(&self, id: &str) -> Option<ThemePreset> {
        let key = id.trim().to_ascii_lowercase();
        if key.is_empty() {
            return None;
        }
        if let Some(custom) = self.custom_presets.get(&key) {
            return Some(custom.clone());
        }
        self.builtin_slots
            .iter()
            .find(|slot| slot.source.meta.id.eq_ignore_ascii_case(&key))
            .map(|slot| slot.get_or_load().clone())
    }

    /// Resolves a theme preset by ID, falling back cleanly to `default_dark()` or `default_light()`.
    pub fn get_or_default(&self, id: &str, prefer_dark: bool) -> ThemePreset {
        self.get(id).unwrap_or_else(|| {
            if prefer_dark {
                default_dark()
            } else {
                default_light()
            }
        })
    }

    /// Resolves a theme preset ID directly into the app's unified [`TdesktopThemePalette`].
    pub fn resolve_palette(
        &self,
        id: &str,
        prefer_dark: bool,
        font_size_px: u32,
        bubble_radius_px: u32,
    ) -> TdesktopThemePalette {
        self.get_or_default(id, prefer_dark)
            .to_tdesktop_palette(font_size_px, bubble_radius_px)
    }

    /// Resolves a theme preset ID directly into [`TdesktopThemePalette`] with an optional custom accent.
    pub fn resolve_palette_with_accent(
        &self,
        id: &str,
        accent_override: Option<u32>,
        prefer_dark: bool,
        font_size_px: u32,
        bubble_radius_px: u32,
    ) -> TdesktopThemePalette {
        self.get_or_default(id, prefer_dark)
            .to_tdesktop_palette_with_accent(accent_override, font_size_px, bubble_radius_px)
    }

    /// Validates and registers a custom theme preset from JSON; rejects corrupt JSON without panicking.
    pub fn register_custom_json(&mut self, raw: &str) -> Result<String, ThemeParseError> {
        let preset = parse_theme_json(raw)?;
        let key = preset.id.trim().to_ascii_lowercase();
        self.custom_presets.insert(key.clone(), preset);
        Ok(key)
    }

    /// Parses a custom theme JSON string with fault-tolerant fallback to default light/dark theme.
    pub fn load_custom_or_fallback(&mut self, raw: &str, prefer_dark: bool) -> ThemePreset {
        match parse_theme_json(raw) {
            Ok(preset) => {
                let key = preset.id.trim().to_ascii_lowercase();
                self.custom_presets.insert(key, preset.clone());
                preset
            }
            Err(_) => {
                if prefer_dark {
                    default_dark()
                } else {
                    default_light()
                }
            }
        }
    }

    /// Returns all available preset IDs (built-in + custom).
    pub fn all_preset_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .builtin_slots
            .iter()
            .map(|s| s.source.meta.id.to_string())
            .collect();
        for custom_id in self.custom_presets.keys() {
            if !ids.iter().any(|existing| existing == custom_id) {
                ids.push(custom_id.clone());
            }
        }
        ids
    }

    /// Returns the default theme preset for a given [`ThemeVariant`].
    pub fn default_for_variant(&self, variant: ThemeVariant) -> ThemePreset {
        match variant {
            ThemeVariant::Light => self.get_or_default("light", false),
            ThemeVariant::Dark => self.get_or_default("dark", true),
            ThemeVariant::HighContrastLight => self.get_or_default("high-contrast-light", false),
            ThemeVariant::HighContrastDark => self.get_or_default("high-contrast-dark", true),
        }
    }
}

static GLOBAL_THEME_REGISTRY: OnceLock<ThemeRegistry> = OnceLock::new();

/// Returns the lazily initialized global Fabushi [`ThemeRegistry`].
pub fn global_theme_registry() -> &'static ThemeRegistry {
    GLOBAL_THEME_REGISTRY.get_or_init(ThemeRegistry::new)
}
