//! Module definitions for `crates/fabushi_desktop/src/theme`

pub mod assets;
mod assets_embedded;
pub mod dialogs;
pub mod palette;
mod palette_presets;
mod palette_schemes;
mod tdesktop_palette;

pub use assets::{IconName, TelegramAssetSource, tg_icon, tg_icon_path, tg_icon_rgba};
pub use palette::{
    AccentSwatch, PaletteTokens, TdesktopThemeMode, TdesktopThemePalette, ThemePalette,
    WallpaperPreset, ACCENT_SWATCHES, WALLPAPER_PRESETS,
};

pub mod openbot_palette;
pub use openbot_palette::{
    AppThemePalette, CHAT_COLOR_PRESETS, ChatBackdropScene, ChatColorPreset,
    OPENBOT_BADGE_NEW_DARK, OPENBOT_BADGE_NEW_LIGHT, OPENBOT_FELT_AMBER, OPENBOT_FELT_CREAM,
    OPENBOT_FELT_PLUM, OPENBOT_FELT_RASPBERRY, OPENBOT_LAYER_DIALOG, OPENBOT_LAYER_DROPDOWN,
    OPENBOT_LAYER_POPOVER, OPENBOT_LAYER_TOAST, OPENBOT_LAYER_TOOLTIP, OpenBotColorScheme,
    OpenBotPalette, ThemeDirectoryWatcher, ThemeEvalReport, ThemeEvalRequest,
    ThemeHotReloadProbeReport, ThemePaletteError, ThemeSweepReducedMotionProbeReport,
    evaluate_theme_spec, probe_theme_hot_reload, probe_theme_sweep_reduced_motion,
    readable_chat_background, readable_chat_background_for_dark, solid_bubble_takes_dark_text,
    solid_bubble_text_hex, solid_bubble_text_rgb,
};
