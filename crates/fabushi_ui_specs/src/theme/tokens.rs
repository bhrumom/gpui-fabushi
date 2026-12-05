//! Pure-Rust semantic theme tokens, CSS Color 4 premultiplied sRGB mixing,
//! and OKLab readable chat background clamping (zero GPUI dependency).

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Base color scheme (`"dark"` or `"light"`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "lowercase")]
pub enum OpenBotColorScheme {
    #[default]
    Dark,
    Light,
}

impl OpenBotColorScheme {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            _ => None,
        }
    }

    pub const fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    pub const fn is_light(self) -> bool {
        matches!(self, Self::Light)
    }
}

impl fmt::Display for OpenBotColorScheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The 12 required semantic color slots in a custom JSON theme file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenBotThemeColors {
    pub canvas: String,
    pub frame: String,
    pub sidebar: String,
    pub surface: String,
    pub text: String,
    pub text_muted: String,
    pub border: String,
    pub accent: String,
    pub accent_foreground: String,
    pub success: String,
    pub warning: String,
    pub danger: String,
}

/// Validated custom theme palette descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppThemePalette {
    pub id: String,
    pub name: String,
    pub scheme: OpenBotColorScheme,
    pub colors: OpenBotThemeColors,
}

/// Structured validation and I/O errors for theme palettes, colors, and backdrops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemePaletteError {
    Io(String),
    OversizedFile(String),
    InvalidPaletteId(String),
    InvalidJson(String),
    InvalidName(String),
    InvalidAppearance(String),
    InvalidColor(String),
    CssInjectionAttempt(String),
    UnknownBackdropScene(String),
    InvalidFontFamily(String),
}

impl ThemePaletteError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "io_error",
            Self::InvalidFontFamily(_) => "invalid_font_family",
            Self::OversizedFile(_)
            | Self::InvalidPaletteId(_)
            | Self::InvalidJson(_)
            | Self::InvalidName(_)
            | Self::InvalidAppearance(_)
            | Self::InvalidColor(_)
            | Self::CssInjectionAttempt(_)
            | Self::UnknownBackdropScene(_) => "validation_error",
        }
    }

    pub const fn is_validation_error(&self) -> bool {
        !matches!(self, Self::Io(_))
    }
}

impl fmt::Display for ThemePaletteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "theme I/O error: {msg}"),
            Self::OversizedFile(msg) => write!(f, "oversized theme palette file: {msg}"),
            Self::InvalidPaletteId(msg) => write!(f, "invalid theme palette id: {msg}"),
            Self::InvalidJson(msg) => write!(f, "invalid theme palette JSON: {msg}"),
            Self::InvalidName(msg) => write!(f, "invalid theme palette name: {msg}"),
            Self::InvalidAppearance(msg) => write!(f, "invalid theme appearance: {msg}"),
            Self::InvalidColor(msg) => write!(f, "invalid theme color: {msg}"),
            Self::CssInjectionAttempt(msg) => write!(f, "rejected CSS injection attempt: {msg}"),
            Self::UnknownBackdropScene(msg) => write!(f, "unknown chat backdrop scene: {msg}"),
            Self::InvalidFontFamily(msg) => write!(f, "invalid font family: {msg}"),
        }
    }
}

impl std::error::Error for ThemePaletteError {}

impl From<std::io::Error> for ThemePaletteError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

impl From<serde_json::Error> for ThemePaletteError {
    fn from(err: serde_json::Error) -> Self {
        Self::InvalidJson(err.to_string())
    }
}

/// Complete resolved semantic palette with all 58 `--openbot-*` tokens.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenBotPalette {
    pub palette_id: String,
    pub scheme: OpenBotColorScheme,
    pub custom_source: Option<AppThemePalette>,
    pub tokens: BTreeMap<String, String>,
}

/// Exact 58 `--openbot-*` dark defaults.
pub const DARK_DEFAULT_TOKENS: [(&str, &str); 58] = [
    ("--openbot-bg-canvas", "#1a1a1a"),
    ("--openbot-bg-canvas-clear", "rgba(26, 26, 26, 0)"),
    ("--openbot-bg-frame", "#0d0d0d"),
    ("--openbot-bg-sidebar", "#1a1a1a"),
    ("--openbot-bg-native-sidebar", "#141414"),
    ("--openbot-bg-sheet", "#141414"),
    ("--openbot-bg-sheet-inset", "#101010"),
    ("--openbot-bg-grouped", "#212121"),
    ("--openbot-bg-surface", "#212121"),
    ("--openbot-bg-surface-raised", "#242424"),
    ("--openbot-bg-control", "#212121"),
    ("--openbot-bg-control-hover", "#242424"),
    ("--openbot-bg-control-active", "#2a2a2a"),
    ("--openbot-tabs-bar-bg", "#212121"),
    ("--openbot-tabs-pill-bg", "#2a2a2a"),
    ("--openbot-marketplace-detail-bg", "#111111"),
    ("--openbot-bg-overlay", "rgba(26, 26, 26, 0.92)"),
    ("--openbot-bg-glass", "rgba(33, 33, 33, 0.76)"),
    ("--openbot-scroll-edge-overlay", "rgba(0, 0, 0, 0.72)"),
    ("--openbot-border", "rgba(255, 255, 255, 0.035)"),
    ("--openbot-border-strong", "rgba(255, 255, 255, 0.045)"),
    ("--openbot-border-grouped", "#333335"),
    ("--openbot-dialog-ring", "rgba(255, 255, 255, 0.1)"),
    ("--openbot-image-outline", "rgba(255, 255, 255, 0.1)"),
    ("--openbot-hover", "rgba(255, 255, 255, 0.06)"),
    ("--openbot-text-primary", "#ffffff"),
    ("--openbot-text-secondary", "#dcdcdc"),
    ("--openbot-text-muted", "#979797"),
    ("--openbot-text-dim", "#6a6a6a"),
    ("--openbot-text-placeholder", "#bfbfbf"),
    ("--openbot-text-readable", "rgba(255, 255, 255, 0.52)"),
    ("--openbot-text-grouped-secondary", "#96969b"),
    ("--openbot-settings-text-muted", "rgba(255, 255, 255, 0.59)"),
    ("--openbot-surface-light", "#f0f0f0"),
    ("--openbot-text-on-light", "#141414"),
    ("--openbot-text-muted-on-light", "rgba(20, 20, 20, 0.52)"),
    ("--openbot-text-dim-on-light", "rgba(20, 20, 20, 0.36)"),
    ("--openbot-border-on-light", "rgba(20, 20, 20, 0.14)"),
    ("--openbot-accent", "#007cf7"),
    ("--openbot-accent-hover", "#1f8fff"),
    ("--openbot-accent-text", "#42a0ff"),
    ("--openbot-accent-soft", "rgba(0, 124, 247, 0.16)"),
    ("--openbot-accent-strong", "rgba(0, 124, 247, 0.34)"),
    ("--openbot-text-on-accent", "#ffffff"),
    ("--openbot-success", "#31cf76"),
    ("--openbot-success-text", "#31cf76"),
    ("--openbot-success-soft", "rgba(49, 207, 118, 0.12)"),
    ("--openbot-success-wash", "rgba(49, 207, 118, 0.045)"),
    ("--openbot-warning", "#ff9412"),
    ("--openbot-warning-text", "#ff9412"),
    ("--openbot-warning-soft", "rgba(255, 148, 18, 0.12)"),
    ("--openbot-danger", "#fd2f3b"),
    ("--openbot-danger-hover", "#fd5d67"),
    ("--openbot-danger-text", "#ff6069"),
    ("--openbot-danger-soft", "rgba(253, 47, 59, 0.16)"),
    ("--openbot-danger-soft-hover", "rgba(253, 47, 59, 0.28)"),
    ("--openbot-danger-focus", "rgba(253, 47, 59, 0.4)"),
    ("--openbot-danger-border", "rgba(253, 47, 59, 0.5)"),
];

/// Exact 58 `--openbot-*` light defaults.
pub const LIGHT_DEFAULT_TOKENS: [(&str, &str); 58] = [
    ("--openbot-bg-canvas", "#f5f5f6"),
    ("--openbot-bg-canvas-clear", "rgba(245, 245, 246, 0)"),
    ("--openbot-bg-frame", "#e8e8eb"),
    ("--openbot-bg-sidebar", "#f5f5f6"),
    ("--openbot-bg-native-sidebar", "#f5f5f6"),
    ("--openbot-bg-sheet", "#ffffff"),
    ("--openbot-bg-sheet-inset", "#f0f0f2"),
    ("--openbot-bg-grouped", "#ffffff"),
    ("--openbot-bg-surface", "#ffffff"),
    ("--openbot-bg-surface-raised", "#fcfcfc"),
    ("--openbot-bg-control", "#ffffff"),
    ("--openbot-bg-control-hover", "#f0f0f2"),
    ("--openbot-bg-control-active", "#e8e8eb"),
    ("--openbot-tabs-bar-bg", "#ececee"),
    ("--openbot-tabs-pill-bg", "#ffffff"),
    ("--openbot-marketplace-detail-bg", "#ececee"),
    ("--openbot-bg-overlay", "rgba(245, 245, 246, 0.92)"),
    ("--openbot-bg-glass", "rgba(255, 255, 255, 0.76)"),
    ("--openbot-scroll-edge-overlay", "rgba(245, 245, 246, 0.72)"),
    ("--openbot-border", "rgba(20, 20, 20, 0.07)"),
    ("--openbot-border-strong", "rgba(20, 20, 20, 0.1)"),
    ("--openbot-border-grouped", "#e3e3e6"),
    ("--openbot-dialog-ring", "rgba(20, 20, 20, 0.1)"),
    ("--openbot-image-outline", "rgba(20, 20, 20, 0.1)"),
    ("--openbot-hover", "rgba(20, 20, 20, 0.05)"),
    ("--openbot-text-primary", "#141414"),
    ("--openbot-text-secondary", "#3a3a3c"),
    ("--openbot-text-muted", "#6b6b70"),
    ("--openbot-text-dim", "#8e8e93"),
    ("--openbot-text-placeholder", "#5c5c61"),
    ("--openbot-text-readable", "rgba(20, 20, 20, 0.6)"),
    ("--openbot-text-grouped-secondary", "#6b6b70"),
    ("--openbot-settings-text-muted", "rgba(20, 20, 20, 0.6)"),
    ("--openbot-surface-light", "#1c1c1e"),
    ("--openbot-text-on-light", "#ffffff"),
    ("--openbot-text-muted-on-light", "rgba(255, 255, 255, 0.64)"),
    ("--openbot-text-dim-on-light", "rgba(255, 255, 255, 0.4)"),
    ("--openbot-border-on-light", "rgba(255, 255, 255, 0.16)"),
    ("--openbot-accent", "#007cf7"),
    ("--openbot-accent-hover", "#006ad4"),
    ("--openbot-accent-text", "#0064c8"),
    ("--openbot-accent-soft", "rgba(0, 124, 247, 0.12)"),
    ("--openbot-accent-strong", "rgba(0, 124, 247, 0.26)"),
    ("--openbot-text-on-accent", "#ffffff"),
    ("--openbot-success", "#1fa85a"),
    ("--openbot-success-text", "#187a41"),
    ("--openbot-success-soft", "rgba(31, 168, 90, 0.12)"),
    ("--openbot-success-wash", "rgba(31, 168, 90, 0.06)"),
    ("--openbot-warning", "#f08a00"),
    ("--openbot-warning-text", "#9c5200"),
    ("--openbot-warning-soft", "rgba(240, 138, 0, 0.14)"),
    ("--openbot-danger", "#e8222d"),
    ("--openbot-danger-hover", "#f04a53"),
    ("--openbot-danger-text", "#c0141d"),
    ("--openbot-danger-soft", "rgba(232, 34, 45, 0.12)"),
    ("--openbot-danger-soft-hover", "rgba(232, 34, 45, 0.2)"),
    ("--openbot-danger-focus", "rgba(232, 34, 45, 0.36)"),
    ("--openbot-danger-border", "rgba(232, 34, 45, 0.45)"),
];

fn format_css_alpha(alpha: f64) -> String {
    let clamped = alpha.clamp(0.0, 1.0);
    if clamped <= 1e-9 {
        return "0".to_string();
    }
    if (clamped - 1.0).abs() <= 1e-9 {
        return "1".to_string();
    }
    let formatted = format!("{clamped:.6}");
    let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn parse_hex_rgb_or_rgba(raw: &str) -> Result<(u8, u8, u8, f64), ThemePaletteError> {
    if super::watcher_validate::is_css_injection_like(raw) {
        return Err(ThemePaletteError::CssInjectionAttempt(format!(
            "rejected potential CSS injection value: {raw}"
        )));
    }
    let bytes = raw.as_bytes();
    if (bytes.len() != 7 && bytes.len() != 9) || bytes[0] != b'#' {
        return Err(ThemePaletteError::InvalidColor(format!(
            "expected #RRGGBB or #RRGGBBAA hex color, got: {raw}"
        )));
    }
    if !bytes[1..].iter().all(u8::is_ascii_hexdigit) {
        return Err(ThemePaletteError::InvalidColor(format!(
            "non-hex digit in color: {raw}"
        )));
    }
    let r = u8::from_str_radix(&raw[1..3], 16)
        .map_err(|e| ThemePaletteError::InvalidColor(e.to_string()))?;
    let g = u8::from_str_radix(&raw[3..5], 16)
        .map_err(|e| ThemePaletteError::InvalidColor(e.to_string()))?;
    let b = u8::from_str_radix(&raw[5..7], 16)
        .map_err(|e| ThemePaletteError::InvalidColor(e.to_string()))?;
    let a = if bytes.len() == 9 {
        let alpha_u8 = u8::from_str_radix(&raw[7..9], 16)
            .map_err(|e| ThemePaletteError::InvalidColor(e.to_string()))?;
        f64::from(alpha_u8) / 255.0
    } else {
        1.0
    };
    Ok((r, g, b, a))
}

fn parse_srgb_components(raw: &str) -> Result<(f64, f64, f64, f64), ThemePaletteError> {
    if raw == "transparent" {
        return Ok((0.0, 0.0, 0.0, 0.0));
    }
    if let Some(inner) = raw.strip_prefix("rgba(").and_then(|s| s.strip_suffix(')')) {
        if inner
            .bytes()
            .any(|b| matches!(b, b';' | b'{' | b'}' | b'(' | b')' | b'<' | b'>' | b'\\'))
        {
            return Err(ThemePaletteError::CssInjectionAttempt(format!(
                "rejected malformed rgba() color: {raw}"
            )));
        }
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() == 4 {
            let r = parts[0]
                .parse::<u8>()
                .map_err(|_| ThemePaletteError::InvalidColor(raw.to_string()))?;
            let g = parts[1]
                .parse::<u8>()
                .map_err(|_| ThemePaletteError::InvalidColor(raw.to_string()))?;
            let b = parts[2]
                .parse::<u8>()
                .map_err(|_| ThemePaletteError::InvalidColor(raw.to_string()))?;
            let a = parts[3]
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
                .ok_or_else(|| ThemePaletteError::InvalidColor(raw.to_string()))?;
            return Ok((f64::from(r), f64::from(g), f64::from(b), a));
        }
        return Err(ThemePaletteError::InvalidColor(raw.to_string()));
    }
    let (r, g, b, a) = parse_hex_rgb_or_rgba(raw)?;
    Ok((f64::from(r), f64::from(g), f64::from(b), a))
}

/// CSS Color 4 premultiplied `color-mix(in srgb, <color> <percent>%, transparent)`.
pub fn srgb_clear(color: &str, percent: f64) -> Result<String, ThemePaletteError> {
    if !percent.is_finite() {
        return Err(ThemePaletteError::InvalidColor(format!(
            "non-finite clear percentage: {percent}"
        )));
    }
    let (r, g, b, a) = parse_srgb_components(color)?;
    let pct = (percent / 100.0).clamp(0.0, 1.0);
    let a_out = (a * pct).clamp(0.0, 1.0);
    let r_u8 = (r + 0.5).floor().clamp(0.0, 255.0) as u8;
    let g_u8 = (g + 0.5).floor().clamp(0.0, 255.0) as u8;
    let b_u8 = (b + 0.5).floor().clamp(0.0, 255.0) as u8;
    if (a_out - 1.0).abs() <= 1e-9 {
        Ok(format!("#{r_u8:02x}{g_u8:02x}{b_u8:02x}"))
    } else {
        Ok(format!(
            "rgba({r_u8}, {g_u8}, {b_u8}, {})",
            format_css_alpha(a_out)
        ))
    }
}

/// CSS Color 4 premultiplied `color-mix(in srgb, <color>, <other> <percent>%)`.
pub fn srgb_mix(color: &str, other: &str, percent: f64) -> Result<String, ThemePaletteError> {
    if !percent.is_finite() {
        return Err(ThemePaletteError::InvalidColor(format!(
            "non-finite mix percentage: {percent}"
        )));
    }
    let (r1, g1, b1, a1) = parse_srgb_components(color)?;
    let (r2, g2, b2, a2) = parse_srgb_components(other)?;
    let p2 = (percent / 100.0).clamp(0.0, 1.0);
    let p1 = 1.0 - p2;
    let a_out = (a1 * p1 + a2 * p2).clamp(0.0, 1.0);
    if a_out <= 1e-9 {
        return Ok("rgba(0, 0, 0, 0)".to_string());
    }
    let r_u8 = ((r1 * a1 * p1 + r2 * a2 * p2) / a_out + 0.5)
        .floor()
        .clamp(0.0, 255.0) as u8;
    let g_u8 = ((g1 * a1 * p1 + g2 * a2 * p2) / a_out + 0.5)
        .floor()
        .clamp(0.0, 255.0) as u8;
    let b_u8 = ((b1 * a1 * p1 + b2 * a2 * p2) / a_out + 0.5)
        .floor()
        .clamp(0.0, 255.0) as u8;
    if (a_out - 1.0).abs() <= 1e-9 {
        Ok(format!("#{r_u8:02x}{g_u8:02x}{b_u8:02x}"))
    } else {
        Ok(format!(
            "rgba({r_u8}, {g_u8}, {b_u8}, {})",
            format_css_alpha(a_out)
        ))
    }
}

impl OpenBotPalette {
    fn build_from_pairs(
        palette_id: String,
        scheme: OpenBotColorScheme,
        custom_source: Option<AppThemePalette>,
        entries: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        let mut tokens = BTreeMap::new();
        for (key, val) in entries {
            tokens.insert(key, val);
        }
        Self {
            palette_id,
            scheme,
            custom_source,
            tokens,
        }
    }

    pub fn dark() -> Self {
        Self::build_from_pairs(
            "default-dark".to_string(),
            OpenBotColorScheme::Dark,
            None,
            DARK_DEFAULT_TOKENS
                .iter()
                .map(|&(k, v)| (k.to_string(), v.to_string())),
        )
    }

    pub fn light() -> Self {
        Self::build_from_pairs(
            "default-light".to_string(),
            OpenBotColorScheme::Light,
            None,
            LIGHT_DEFAULT_TOKENS
                .iter()
                .map(|&(k, v)| (k.to_string(), v.to_string())),
        )
    }

    pub fn for_scheme(scheme: OpenBotColorScheme) -> Self {
        match scheme {
            OpenBotColorScheme::Dark => Self::dark(),
            OpenBotColorScheme::Light => Self::light(),
        }
    }

    pub fn from_custom_palette(palette: AppThemePalette) -> Self {
        let base_fallback = Self::for_scheme(palette.scheme);
        let c = &palette.colors;
        let mix_or = |a: &str, b: &str, pct: f64, fallback_key: &str| -> String {
            srgb_mix(a, b, pct).unwrap_or_else(|_| {
                base_fallback
                    .tokens
                    .get(fallback_key)
                    .cloned()
                    .unwrap_or_else(|| "#000000".to_string())
            })
        };
        let clear_or = |a: &str, pct: f64, fallback_key: &str| -> String {
            srgb_clear(a, pct).unwrap_or_else(|_| {
                base_fallback
                    .tokens
                    .get(fallback_key)
                    .cloned()
                    .unwrap_or_else(|| "rgba(0, 0, 0, 0)".to_string())
            })
        };

        let raised = if palette.scheme == OpenBotColorScheme::Light {
            mix_or(&c.canvas, "#ffffff", 70.0, "--openbot-bg-surface")
        } else {
            c.surface.clone()
        };
        let tabs_bar = if palette.scheme == OpenBotColorScheme::Light {
            mix_or(&c.canvas, &c.surface, 30.0, "--openbot-tabs-bar-bg")
        } else {
            c.surface.clone()
        };
        let tabs_pill = if palette.scheme == OpenBotColorScheme::Light {
            raised.clone()
        } else {
            mix_or(&c.surface, &c.text, 8.0, "--openbot-tabs-pill-bg")
        };

        let derived: [(&str, String); 58] = [
            ("--openbot-bg-canvas", c.canvas.clone()),
            (
                "--openbot-bg-canvas-clear",
                clear_or(&c.canvas, 0.0, "--openbot-bg-canvas-clear"),
            ),
            ("--openbot-bg-frame", c.frame.clone()),
            ("--openbot-bg-sidebar", c.sidebar.clone()),
            ("--openbot-bg-native-sidebar", c.sidebar.clone()),
            ("--openbot-bg-sheet", raised.clone()),
            ("--openbot-bg-sheet-inset", c.frame.clone()),
            ("--openbot-bg-grouped", raised.clone()),
            ("--openbot-bg-surface", raised.clone()),
            (
                "--openbot-bg-surface-raised",
                mix_or(&raised, &c.text, 3.0, "--openbot-bg-surface-raised"),
            ),
            ("--openbot-bg-control", raised.clone()),
            (
                "--openbot-bg-control-hover",
                mix_or(&raised, &c.text, 4.0, "--openbot-bg-control-hover"),
            ),
            (
                "--openbot-bg-control-active",
                mix_or(&raised, &c.text, 8.0, "--openbot-bg-control-active"),
            ),
            ("--openbot-tabs-bar-bg", tabs_bar),
            ("--openbot-tabs-pill-bg", tabs_pill),
            ("--openbot-marketplace-detail-bg", c.frame.clone()),
            (
                "--openbot-bg-overlay",
                clear_or(&c.canvas, 92.0, "--openbot-bg-overlay"),
            ),
            (
                "--openbot-bg-glass",
                clear_or(&raised, 76.0, "--openbot-bg-glass"),
            ),
            (
                "--openbot-scroll-edge-overlay",
                clear_or(&c.canvas, 72.0, "--openbot-scroll-edge-overlay"),
            ),
            (
                "--openbot-border",
                clear_or(&c.border, 35.0, "--openbot-border"),
            ),
            (
                "--openbot-border-strong",
                clear_or(&c.border, 50.0, "--openbot-border-strong"),
            ),
            ("--openbot-border-grouped", c.border.clone()),
            (
                "--openbot-dialog-ring",
                clear_or(&c.border, 70.0, "--openbot-dialog-ring"),
            ),
            (
                "--openbot-image-outline",
                clear_or(&c.border, 60.0, "--openbot-image-outline"),
            ),
            ("--openbot-hover", clear_or(&c.text, 5.0, "--openbot-hover")),
            ("--openbot-text-primary", c.text.clone()),
            (
                "--openbot-text-secondary",
                mix_or(&c.text, &c.text_muted, 25.0, "--openbot-text-secondary"),
            ),
            ("--openbot-text-muted", c.text_muted.clone()),
            (
                "--openbot-text-dim",
                mix_or(&c.text_muted, &c.canvas, 30.0, "--openbot-text-dim"),
            ),
            ("--openbot-text-placeholder", c.text_muted.clone()),
            ("--openbot-text-readable", c.text_muted.clone()),
            ("--openbot-text-grouped-secondary", c.text_muted.clone()),
            ("--openbot-settings-text-muted", c.text_muted.clone()),
            ("--openbot-surface-light", c.text.clone()),
            ("--openbot-text-on-light", c.canvas.clone()),
            (
                "--openbot-text-muted-on-light",
                clear_or(&c.canvas, 64.0, "--openbot-text-muted-on-light"),
            ),
            (
                "--openbot-text-dim-on-light",
                clear_or(&c.canvas, 40.0, "--openbot-text-dim-on-light"),
            ),
            (
                "--openbot-border-on-light",
                clear_or(&c.canvas, 16.0, "--openbot-border-on-light"),
            ),
            ("--openbot-accent", c.accent.clone()),
            (
                "--openbot-accent-hover",
                mix_or(&c.accent, &c.text, 15.0, "--openbot-accent-hover"),
            ),
            ("--openbot-accent-text", c.accent.clone()),
            (
                "--openbot-accent-soft",
                clear_or(&c.accent, 16.0, "--openbot-accent-soft"),
            ),
            (
                "--openbot-accent-strong",
                clear_or(&c.accent, 34.0, "--openbot-accent-strong"),
            ),
            ("--openbot-text-on-accent", c.accent_foreground.clone()),
            ("--openbot-success", c.success.clone()),
            ("--openbot-success-text", c.success.clone()),
            (
                "--openbot-success-soft",
                clear_or(&c.success, 14.0, "--openbot-success-soft"),
            ),
            (
                "--openbot-success-wash",
                clear_or(&c.success, 6.0, "--openbot-success-wash"),
            ),
            ("--openbot-warning", c.warning.clone()),
            ("--openbot-warning-text", c.warning.clone()),
            (
                "--openbot-warning-soft",
                clear_or(&c.warning, 14.0, "--openbot-warning-soft"),
            ),
            ("--openbot-danger", c.danger.clone()),
            (
                "--openbot-danger-hover",
                mix_or(&c.danger, &c.text, 15.0, "--openbot-danger-hover"),
            ),
            ("--openbot-danger-text", c.danger.clone()),
            (
                "--openbot-danger-soft",
                clear_or(&c.danger, 14.0, "--openbot-danger-soft"),
            ),
            (
                "--openbot-danger-soft-hover",
                clear_or(&c.danger, 22.0, "--openbot-danger-soft-hover"),
            ),
            (
                "--openbot-danger-focus",
                clear_or(&c.danger, 36.0, "--openbot-danger-focus"),
            ),
            (
                "--openbot-danger-border",
                clear_or(&c.danger, 45.0, "--openbot-danger-border"),
            ),
        ];

        let palette_id = palette.id.clone();
        let scheme = palette.scheme;
        Self::build_from_pairs(
            palette_id,
            scheme,
            Some(palette),
            derived.into_iter().map(|(k, v)| (k.to_string(), v)),
        )
    }

    pub fn from_theme_json_path(path: &Path) -> Result<Self, ThemePaletteError> {
        let parsed = super::watcher_validate::read_theme_palette_file(path)?;
        Ok(Self::from_custom_palette(parsed))
    }

    pub fn token(&self, name: &str) -> Option<&str> {
        self.tokens.get(name).map(String::as_str)
    }
}
