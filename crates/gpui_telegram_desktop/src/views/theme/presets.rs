//! Unified Fabushi theme presets and fault-tolerant JSON theme loader (`OC-F35`).
//!
//! Preserves the canonical default Light (`TdesktopThemeMode::Day`) and Dark
//! (`TdesktopThemeMode::Night`) palettes identically by delegating directly to
//! [`TdesktopThemePalette::build`], while adding expanded built-in presets and
//! WCAG AAA high-contrast dark/light themes without duplicating core palette structs.

use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Visual polarity & contrast classification for a registered theme preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeVariant {
    Light,
    Dark,
    HighContrastLight,
    HighContrastDark,
}

impl ThemeVariant {
    /// Returns `true` for dark and high-contrast dark variants.
    #[inline]
    pub const fn is_dark(self) -> bool {
        matches!(self, Self::Dark | Self::HighContrastDark)
    }

    /// Returns `true` for high-contrast accessibility variants.
    #[inline]
    pub const fn is_high_contrast(self) -> bool {
        matches!(self, Self::HighContrastLight | Self::HighContrastDark)
    }

    /// Maps this variant to its base [`TdesktopThemeMode`].
    #[inline]
    pub const fn base_mode(self) -> TdesktopThemeMode {
        if self.is_dark() {
            TdesktopThemeMode::Night
        } else {
            TdesktopThemeMode::Day
        }
    }
}

/// Optional semantic surface token overrides for expanded or high-contrast presets.
///
/// Built-in default `light` and `dark` presets leave this `None` so they resolve
/// directly from [`TdesktopThemePalette::build`] with zero duplicate token definitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeTokenOverrides {
    pub window_bg: u32,
    pub surface_bg: u32,
    pub card_bg: u32,
    pub stage_bg: u32,
    pub text_primary: u32,
    pub text_secondary: u32,
    pub border_fg: u32,
    pub code_bg: u32,
    pub code_fg: u32,
    pub danger: u32,
    pub success: u32,
}

/// Serializable theme preset definition stored in the lazy multi-theme registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemePreset {
    pub id: String,
    pub name: String,
    pub name_zh: String,
    pub variant: ThemeVariant,
    pub high_contrast: bool,
    pub accent_hex: u32,
    #[serde(default)]
    pub mode_name: Option<String>,
    #[serde(default)]
    pub overrides: Option<ThemeTokenOverrides>,
}

/// Lightweight metadata entry for enumerating presets without forcing lazy JSON parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePresetMeta {
    pub id: &'static str,
    pub name: &'static str,
    pub name_zh: &'static str,
    pub variant: ThemeVariant,
    pub high_contrast: bool,
}

/// Typed validation/deserialization error returned when loading a custom theme JSON payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeParseError {
    InvalidJson(String),
    EmptyField(&'static str),
    InvalidColorHex { field: &'static str, value: u32 },
}

impl fmt::Display for ThemeParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidJson(msg) => write!(f, "invalid theme JSON: {msg}"),
            Self::EmptyField(field) => write!(f, "theme JSON field '{field}' must not be empty"),
            Self::InvalidColorHex { field, value } => {
                write!(
                    f,
                    "theme color '{field}' out of 24-bit RGB range: 0x{value:X}"
                )
            }
        }
    }
}

impl std::error::Error for ThemeParseError {}

/// Canonical default Light theme preset (delegates directly to `TdesktopThemeMode::Day`).
pub fn default_light() -> ThemePreset {
    ThemePreset {
        id: "light".to_string(),
        name: "Fabushi Light".to_string(),
        name_zh: "发布士浅色".to_string(),
        variant: ThemeVariant::Light,
        high_contrast: false,
        accent_hex: TdesktopThemeMode::Day.default_accent(),
        mode_name: Some("Day".to_string()),
        overrides: None,
    }
}

/// Canonical default Dark theme preset (delegates directly to `TdesktopThemeMode::Night`).
pub fn default_dark() -> ThemePreset {
    ThemePreset {
        id: "dark".to_string(),
        name: "Fabushi Dark".to_string(),
        name_zh: "发布士深色".to_string(),
        variant: ThemeVariant::Dark,
        high_contrast: false,
        accent_hex: TdesktopThemeMode::Night.default_accent(),
        mode_name: Some("Night".to_string()),
        overrides: None,
    }
}

impl Default for ThemePreset {
    fn default() -> Self {
        default_dark()
    }
}

impl ThemePreset {
    /// Resolves this preset into the single unified [`TdesktopThemePalette`] used across the app.
    ///
    /// Default `light`/`dark`/`tinted`/`classic` presets delegate directly to
    /// [`TdesktopThemePalette::build`] so existing palettes remain 100% unchanged.
    pub fn to_tdesktop_palette(
        &self,
        font_size_px: u32,
        bubble_radius_px: u32,
    ) -> TdesktopThemePalette {
        self.to_tdesktop_palette_with_accent(None, font_size_px, bubble_radius_px)
    }

    /// Resolves this preset into [`TdesktopThemePalette`] with an optional user-selected accent hex.
    pub fn to_tdesktop_palette_with_accent(
        &self,
        accent_override: Option<u32>,
        font_size_px: u32,
        bubble_radius_px: u32,
    ) -> TdesktopThemePalette {
        let mode = self
            .mode_name
            .as_deref()
            .map(TdesktopThemeMode::from_name)
            .unwrap_or_else(|| self.variant.base_mode());
        let effective_accent = accent_override
            .filter(|&hex| hex <= 0x00FF_FFFF && hex != 0)
            .unwrap_or(self.accent_hex);
        let mut pal =
            TdesktopThemePalette::build(mode, effective_accent, font_size_px, bubble_radius_px);

        if let Some(ov) = self.overrides {
            pal.window_bg = ov.window_bg;
            pal.nav_rail_bg = ov.surface_bg;
            pal.rail_bg = ov.surface_bg;
            pal.dialogs_bg = ov.surface_bg;
            pal.top_bar_bg = ov.surface_bg;
            pal.topbar_bg = ov.surface_bg;
            pal.compose_bg = ov.surface_bg;
            pal.composer_bg = ov.surface_bg;
            pal.card_bg = ov.card_bg;
            pal.modal_bg = ov.card_bg;
            pal.menu_bg = ov.card_bg;
            pal.input_bg = ov.card_bg;
            pal.stage_bg = ov.stage_bg;
            pal.history_bg = ov.stage_bg;
            pal.text_primary = ov.text_primary;
            pal.text_secondary = ov.text_secondary;
            pal.border_fg = ov.border_fg;
            pal.code_bg = ov.code_bg;
            pal.code_fg = ov.code_fg;
            pal.danger = ov.danger;
            pal.success = ov.success;
        }
        pal
    }
}

fn validate_rgb24(field: &'static str, value: u32) -> Result<(), ThemeParseError> {
    if value > 0x00FF_FFFF {
        return Err(ThemeParseError::InvalidColorHex { field, value });
    }
    Ok(())
}

/// Validates and parses a theme preset JSON payload without ever panicking.
pub fn parse_theme_json(raw: &str) -> Result<ThemePreset, ThemeParseError> {
    let parsed: ThemePreset =
        serde_json::from_str(raw).map_err(|err| ThemeParseError::InvalidJson(err.to_string()))?;
    if parsed.id.trim().is_empty() {
        return Err(ThemeParseError::EmptyField("id"));
    }
    if parsed.name.trim().is_empty() {
        return Err(ThemeParseError::EmptyField("name"));
    }
    validate_rgb24("accent_hex", parsed.accent_hex)?;
    if let Some(ov) = parsed.overrides {
        validate_rgb24("window_bg", ov.window_bg)?;
        validate_rgb24("surface_bg", ov.surface_bg)?;
        validate_rgb24("card_bg", ov.card_bg)?;
        validate_rgb24("stage_bg", ov.stage_bg)?;
        validate_rgb24("text_primary", ov.text_primary)?;
        validate_rgb24("text_secondary", ov.text_secondary)?;
        validate_rgb24("border_fg", ov.border_fg)?;
        validate_rgb24("code_bg", ov.code_bg)?;
        validate_rgb24("code_fg", ov.code_fg)?;
        validate_rgb24("danger", ov.danger)?;
        validate_rgb24("success", ov.success)?;
    }
    Ok(parsed)
}

/// Parses a theme JSON string, falling back cleanly to `default_dark()` or `default_light()`
/// whenever the JSON is corrupt, truncated, or fails validation.
pub fn load_theme_or_default(raw: &str, prefer_dark: bool) -> ThemePreset {
    parse_theme_json(raw).unwrap_or_else(|_| {
        if prefer_dark {
            default_dark()
        } else {
            default_light()
        }
    })
}

/// Descriptor pairing static preset metadata with its raw lazy JSON source.
pub(crate) struct BuiltinThemeSource {
    pub meta: ThemePresetMeta,
    pub json: &'static str,
}

/// Canonical built-in Fabushi multi-theme catalog (parsed lazily per preset on first use).
pub(crate) const BUILTIN_THEME_SOURCES: &[BuiltinThemeSource] = &[
    BuiltinThemeSource {
        meta: ThemePresetMeta {
            id: "dark",
            name: "Fabushi Dark",
            name_zh: "发布士深色",
            variant: ThemeVariant::Dark,
            high_contrast: false,
        },
        json: r#"{"id":"dark","name":"Fabushi Dark","name_zh":"发布士深色","variant":"dark","high_contrast":false,"accent_hex":689407,"mode_name":"Night"}"#,
    },
    BuiltinThemeSource {
        meta: ThemePresetMeta {
            id: "light",
            name: "Fabushi Light",
            name_zh: "发布士浅色",
            variant: ThemeVariant::Light,
            high_contrast: false,
        },
        json: r#"{"id":"light","name":"Fabushi Light","name_zh":"发布士浅色","variant":"light","high_contrast":false,"accent_hex":31487,"mode_name":"Day"}"#,
    },
    BuiltinThemeSource {
        meta: ThemePresetMeta {
            id: "tinted",
            name: "Fabushi Midnight",
            name_zh: "发布士午夜蓝",
            variant: ThemeVariant::Dark,
            high_contrast: false,
        },
        json: r#"{"id":"tinted","name":"Fabushi Midnight","name_zh":"发布士午夜蓝","variant":"dark","high_contrast":false,"accent_hex":689407,"mode_name":"Tinted"}"#,
    },
    BuiltinThemeSource {
        meta: ThemePresetMeta {
            id: "classic",
            name: "Fabushi Classic",
            name_zh: "发布士经典",
            variant: ThemeVariant::Light,
            high_contrast: false,
        },
        json: r#"{"id":"classic","name":"Fabushi Classic","name_zh":"发布士经典","variant":"light","high_contrast":false,"accent_hex":4237283,"mode_name":"Classic"}"#,
    },
    BuiltinThemeSource {
        meta: ThemePresetMeta {
            id: "fabushi-obsidian",
            name: "Fabushi Obsidian",
            name_zh: "发布士曜石黑",
            variant: ThemeVariant::Dark,
            high_contrast: false,
        },
        json: r#"{"id":"fabushi-obsidian","name":"Fabushi Obsidian","name_zh":"发布士曜石黑","variant":"dark","high_contrast":false,"accent_hex":5025782,"mode_name":"Night","overrides":{"window_bg":1184276,"surface_bg":1579034,"card_bg":2105378,"stage_bg":1184276,"text_primary":15921909,"text_secondary":10066335,"border_fg":3289655,"code_bg":1315862,"code_fg":14737632,"danger":15026253,"success":3191904}}"#,
    },
    BuiltinThemeSource {
        meta: ThemePresetMeta {
            id: "fabushi-paper",
            name: "Fabushi Paper",
            name_zh: "发布士宣纸白",
            variant: ThemeVariant::Light,
            high_contrast: false,
        },
        json: r#"{"id":"fabushi-paper","name":"Fabushi Paper","name_zh":"发布士宣纸白","variant":"light","high_contrast":false,"accent_hex":1726696,"mode_name":"Day","overrides":{"window_bg":16447475,"surface_bg":15921127,"card_bg":16777215,"stage_bg":16447475,"text_primary":1973790,"text_secondary":6184542,"border_fg":14407894,"code_bg":15658214,"code_fg":2368548,"danger":13382451,"success":2136154}}"#,
    },
    BuiltinThemeSource {
        meta: ThemePresetMeta {
            id: "nord-frost",
            name: "Nord Frost",
            name_zh: "北欧极光",
            variant: ThemeVariant::Dark,
            high_contrast: false,
        },
        json: r#"{"id":"nord-frost","name":"Nord Frost","name_zh":"北欧极光","variant":"dark","high_contrast":false,"accent_hex":8962256,"mode_name":"Night","overrides":{"window_bg":3028032,"surface_bg":3554378,"card_bg":3883346,"stage_bg":3028032,"text_primary":15528180,"text_secondary":11910859,"border_fg":4997482,"code_bg":2501690,"code_fg":14213103,"danger":12542314,"success":10731148}}"#,
    },
    BuiltinThemeSource {
        meta: ThemePresetMeta {
            id: "tokyo-night",
            name: "Tokyo Night",
            name_zh: "东京夜色",
            variant: ThemeVariant::Dark,
            high_contrast: false,
        },
        json: r#"{"id":"tokyo-night","name":"Tokyo Night","name_zh":"东京夜色","variant":"dark","high_contrast":false,"accent_hex":8036087,"mode_name":"Night","overrides":{"window_bg":1710886,"surface_bg":1447710,"card_bg":2369339,"stage_bg":1710886,"text_primary":12635381,"text_secondary":7963814,"border_fg":3488858,"code_bg":1316126,"code_fg":11124989,"danger":16217742,"success":10407530}}"#,
    },
    BuiltinThemeSource {
        meta: ThemePresetMeta {
            id: "solarized-light",
            name: "Solarized Light",
            name_zh: "日光浅色",
            variant: ThemeVariant::Light,
            high_contrast: false,
        },
        json: r#"{"id":"solarized-light","name":"Solarized Light","name_zh":"日光浅色","variant":"light","high_contrast":false,"accent_hex":2526162,"mode_name":"Day","overrides":{"window_bg":16643811,"surface_bg":15656661,"card_bg":16643811,"stage_bg":16643811,"text_primary":5795459,"text_secondary":6649723,"border_fg":14274763,"code_bg":15656661,"code_fg":5140086,"danger":14430767,"success":8755456}}"#,
    },
    BuiltinThemeSource {
        meta: ThemePresetMeta {
            id: "high-contrast-dark",
            name: "High Contrast Dark",
            name_zh: "高对比度深色",
            variant: ThemeVariant::HighContrastDark,
            high_contrast: true,
        },
        json: r#"{"id":"high-contrast-dark","name":"High Contrast Dark","name_zh":"高对比度深色","variant":"high_contrast_dark","high_contrast":true,"accent_hex":5030655,"mode_name":"Night","overrides":{"window_bg":0,"surface_bg":657930,"card_bg":1315860,"stage_bg":0,"text_primary":16777215,"text_secondary":14737632,"border_fg":11184810,"code_bg":657930,"code_fg":16777215,"danger":16733525,"success":4063078}}"#,
    },
    BuiltinThemeSource {
        meta: ThemePresetMeta {
            id: "high-contrast-light",
            name: "High Contrast Light",
            name_zh: "高对比度浅色",
            variant: ThemeVariant::HighContrastLight,
            high_contrast: true,
        },
        json: r#"{"id":"high-contrast-light","name":"High Contrast Light","name_zh":"高对比度浅色","variant":"high_contrast_light","high_contrast":true,"accent_hex":21196,"mode_name":"Day","overrides":{"window_bg":16777215,"surface_bg":16119285,"card_bg":16777215,"stage_bg":16777215,"text_primary":0,"text_secondary":2236962,"border_fg":3355443,"code_bg":15790320,"code_fg":0,"danger":11796480,"success":26368}}"#,
    },
];
