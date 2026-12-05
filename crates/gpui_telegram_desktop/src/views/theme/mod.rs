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
    ThemeParseError, ThemePreset, ThemePresetMeta, ThemeTokenOverrides, ThemeVariant,
    default_dark, default_light, load_theme_or_default, parse_theme_json,
};
pub use registry::{ThemeRegistry, global_theme_registry};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};

    #[std::prelude::v1::test]
    fn lazy_registry_defers_parsing_and_preserves_default_light_dark() {
        let reg = ThemeRegistry::new();
        assert_eq!(reg.loaded_builtin_count(), 0);
        let meta = reg.list_builtin_meta();
        assert!(meta.len() >= 8);
        assert_eq!(reg.loaded_builtin_count(), 0);

        let light_pal = reg.resolve_palette("light", false, 14, 12);
        let expected_light =
            TdesktopThemePalette::build(TdesktopThemeMode::Day, TdesktopThemeMode::Day.default_accent(), 14, 12);
        assert_eq!(light_pal, expected_light);

        let dark_pal = reg.resolve_palette("dark", true, 14, 12);
        let expected_dark =
            TdesktopThemePalette::build(TdesktopThemeMode::Night, TdesktopThemeMode::Night.default_accent(), 14, 12);
        assert_eq!(dark_pal, expected_dark);
        assert_eq!(reg.loaded_builtin_count(), 2);
    }

    #[std::prelude::v1::test]
    fn high_contrast_and_expanded_presets_load_cleanly() {
        let reg = global_theme_registry();
        let hc = reg.high_contrast_presets();
        assert!(hc.len() >= 2);
        let hc_dark = reg.get("high-contrast-dark").expect("high-contrast-dark");
        assert!(hc_dark.high_contrast);
        assert_eq!(hc_dark.variant, ThemeVariant::HighContrastDark);
        let pal = hc_dark.to_tdesktop_palette(14, 12);
        assert_eq!(pal.window_bg, 0x000000);
        assert_eq!(pal.text_primary, 0xFFFFFF);

        let hc_light = reg.get("high-contrast-light").expect("high-contrast-light");
        assert!(hc_light.high_contrast);
        assert_eq!(hc_light.variant, ThemeVariant::HighContrastLight);
        let lpal = hc_light.to_tdesktop_palette(14, 12);
        assert_eq!(lpal.window_bg, 0xFFFFFF);
        assert_eq!(lpal.text_primary, 0x000000);
    }

    #[std::prelude::v1::test]
    fn corrupt_or_invalid_theme_json_falls_back_to_default_without_panicking() {
        let mut reg = ThemeRegistry::new();
        assert!(reg.register_custom_json("{not valid json").is_err());
        assert!(reg
            .register_custom_json(r#"{"id":"","name":"Bad","name_zh":"坏","variant":"dark","high_contrast":false,"accent_hex":0}"#)
            .is_err());
        assert!(reg
            .register_custom_json(r#"{"id":"bad-rgb","name":"Bad","name_zh":"坏","variant":"dark","high_contrast":false,"accent_hex":4294967295}"#)
            .is_err());

        let fallback_dark = reg.load_custom_or_fallback("{corrupt!!", true);
        assert_eq!(fallback_dark.id, "dark");
        let fallback_light = reg.load_custom_or_fallback("{corrupt!!", false);
        assert_eq!(fallback_light.id, "light");

        let ok = load_theme_or_default(
            r#"{"id":"custom-jade","name":"Fabushi Jade","name_zh":"发布士翡翠","variant":"dark","high_contrast":false,"accent_hex":3191904}"#,
            true,
        );
        assert_eq!(ok.id, "custom-jade");
    }
}
