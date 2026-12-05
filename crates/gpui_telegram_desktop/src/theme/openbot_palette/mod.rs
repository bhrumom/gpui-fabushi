//! OpenBot semantic theme engine (`OB-F05`):
//! - `tokens`: 58 `--openbot-*` tokens, CSS Color 4 premultiplied mixing, OKLab `readable_chat_background`
//! - `watcher`: `<id>.json` theme validator, CSS-injection guard, `AppearancePreferenceStore`, `ThemeDirectoryWatcher`
//! - `transitions`: `sweepTheme` (`1200ms`) & `beam` (`1400ms`) shaders and GPUI overlays
//! - `backdrops`: 6 procedural pixel-art `ChatBackdrop` scenes, `CALM_CENTER = 0.55`, and `CustomBackdropModel`
//!
//! Pure specification evaluation (`evaluate_theme_spec`, `probe_theme_hot_reload`,
//! `probe_theme_sweep_reduced_motion`) delegates to `fabushi_ui_specs::theme`.

pub mod backdrops;
pub mod tokens;
pub mod transitions;
pub mod watcher;

pub use backdrops::*;
pub use tokens::*;
pub use transitions::*;
pub use watcher::*;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use fabushi_ui_specs::theme as specs_theme;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ThemeEvalRequest {
    pub mode: Option<String>,
    pub theme_json: Option<PathBuf>,
    pub themes_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub backdrop: Option<String>,
    pub chat_color: Option<String>,
    pub reduced_motion: bool,
    pub persist: bool,
    pub viewport_width_px: Option<u32>,
    pub viewport_height_px: Option<u32>,
    pub elapsed_sec: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeChatBackgroundEval {
    pub light: String,
    pub dark: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThemeBackdropEval {
    pub scene: String,
    pub canonical_scene: String,
    pub base_hex: String,
    pub cell_px: u32,
    pub calm_center_alpha: f64,
    pub animated: bool,
    pub time_sec: f64,
    pub draw_cells: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeTransitionEval {
    pub kind: String,
    pub duration_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThemeEvalReport {
    pub mode: String,
    pub palette_id: String,
    pub token_count: usize,
    pub tokens: BTreeMap<String, String>,
    pub chat_background: ThemeChatBackgroundEval,
    pub backdrop: ThemeBackdropEval,
    pub transition: ThemeTransitionEval,
    pub loaded_palettes: Vec<AppThemePalette>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persisted_path: Option<PathBuf>,
}

fn map_theme_err(err: specs_theme::ThemePaletteError) -> ThemePaletteError {
    match err {
        specs_theme::ThemePaletteError::Io(m) => ThemePaletteError::Io(m),
        specs_theme::ThemePaletteError::OversizedFile(m) => ThemePaletteError::OversizedFile(m),
        specs_theme::ThemePaletteError::InvalidPaletteId(m) => {
            ThemePaletteError::InvalidPaletteId(m)
        }
        specs_theme::ThemePaletteError::InvalidJson(m) => ThemePaletteError::InvalidJson(m),
        specs_theme::ThemePaletteError::InvalidName(m) => ThemePaletteError::InvalidName(m),
        specs_theme::ThemePaletteError::InvalidAppearance(m) => {
            ThemePaletteError::InvalidAppearance(m)
        }
        specs_theme::ThemePaletteError::InvalidColor(m) => ThemePaletteError::InvalidColor(m),
        specs_theme::ThemePaletteError::CssInjectionAttempt(m) => {
            ThemePaletteError::CssInjectionAttempt(m)
        }
        specs_theme::ThemePaletteError::UnknownBackdropScene(m) => {
            ThemePaletteError::UnknownBackdropScene(m)
        }
        specs_theme::ThemePaletteError::InvalidFontFamily(m) => {
            ThemePaletteError::InvalidFontFamily(m)
        }
    }
}

fn map_scheme(scheme: specs_theme::OpenBotColorScheme) -> OpenBotColorScheme {
    match scheme {
        specs_theme::OpenBotColorScheme::Dark => OpenBotColorScheme::Dark,
        specs_theme::OpenBotColorScheme::Light => OpenBotColorScheme::Light,
    }
}

fn map_palette(p: specs_theme::AppThemePalette) -> AppThemePalette {
    AppThemePalette {
        id: p.id,
        name: p.name,
        scheme: map_scheme(p.scheme),
        colors: OpenBotThemeColors {
            canvas: p.colors.canvas,
            frame: p.colors.frame,
            sidebar: p.colors.sidebar,
            surface: p.colors.surface,
            text: p.colors.text,
            text_muted: p.colors.text_muted,
            border: p.colors.border,
            accent: p.colors.accent,
            accent_foreground: p.colors.accent_foreground,
            success: p.colors.success,
            warning: p.colors.warning,
            danger: p.colors.danger,
        },
    }
}

/// Evaluates an OpenBot theme, chat background, backdrop, and transition specification via `fabushi_ui_specs`.
pub fn evaluate_theme_spec(req: &ThemeEvalRequest) -> Result<ThemeEvalReport, ThemePaletteError> {
    let specs_req = specs_theme::ThemeEvalRequest {
        mode: req.mode.clone(),
        theme_json: req.theme_json.clone(),
        themes_dir: req.themes_dir.clone(),
        data_dir: req.data_dir.clone(),
        backdrop: req.backdrop.clone(),
        chat_color: req.chat_color.clone(),
        reduced_motion: req.reduced_motion,
        persist: req.persist,
        viewport_width_px: req.viewport_width_px,
        viewport_height_px: req.viewport_height_px,
        elapsed_sec: req.elapsed_sec,
    };
    let rep = specs_theme::evaluate_theme_spec(&specs_req).map_err(map_theme_err)?;
    Ok(ThemeEvalReport {
        mode: rep.mode,
        palette_id: rep.palette_id,
        token_count: rep.token_count,
        tokens: rep.tokens,
        chat_background: ThemeChatBackgroundEval {
            light: rep.chat_background.light,
            dark: rep.chat_background.dark,
        },
        backdrop: ThemeBackdropEval {
            scene: rep.backdrop.scene,
            canonical_scene: rep.backdrop.canonical_scene,
            base_hex: rep.backdrop.base_hex,
            cell_px: rep.backdrop.cell_px,
            calm_center_alpha: rep.backdrop.calm_center_alpha,
            animated: rep.backdrop.animated,
            time_sec: rep.backdrop.time_sec,
            draw_cells: rep.backdrop.draw_cells,
        },
        transition: ThemeTransitionEval {
            kind: rep.transition.kind,
            duration_ms: rep.transition.duration_ms,
        },
        loaded_palettes: rep.loaded_palettes.into_iter().map(map_palette).collect(),
        persisted_path: rep.persisted_path,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeHotReloadProbeReport {
    pub watcher_triggered: bool,
    pub reload_count: u64,
    pub palette_id: String,
    pub active_canvas: String,
    pub rewritten_canvas: String,
    pub refused_fallback_canvas: String,
    pub restored_canvas: String,
    pub css_injection_refused: bool,
}

/// Runs the live `theme-hot-reload` probe via `fabushi_ui_specs::theme`.
pub fn probe_theme_hot_reload(
    base_dir: Option<&Path>,
) -> Result<ThemeHotReloadProbeReport, ThemePaletteError> {
    let rep = specs_theme::probe_theme_hot_reload(base_dir).map_err(map_theme_err)?;
    Ok(ThemeHotReloadProbeReport {
        watcher_triggered: rep.watcher_triggered,
        reload_count: rep.reload_count,
        palette_id: rep.palette_id,
        active_canvas: rep.active_canvas,
        rewritten_canvas: rep.rewritten_canvas,
        refused_fallback_canvas: rep.refused_fallback_canvas,
        restored_canvas: rep.restored_canvas,
        css_injection_refused: rep.css_injection_refused,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThemeSweepReducedMotionProbeReport {
    pub reduced_motion: bool,
    pub transition_kind: String,
    pub sweep_duration_ms: u32,
    pub beam_duration_ms: u32,
    pub down: bool,
    pub backdrop_animated: bool,
    pub backdrop_time_sec: f64,
    pub calm_center_alpha: f64,
}

/// Evaluates `sweepTheme` (`1200ms -> 0ms`), `beam` (`1400ms -> 0ms`), and `ChatBackdrop` (`STILL_TIME = 42s`)
/// under `reduced_motion` via `fabushi_ui_specs::theme` (pure `(f32, f32)` coordinates, zero GPUI).
pub fn probe_theme_sweep_reduced_motion(
    reduced_motion: bool,
) -> ThemeSweepReducedMotionProbeReport {
    let rep = specs_theme::probe_theme_sweep_reduced_motion(reduced_motion);
    ThemeSweepReducedMotionProbeReport {
        reduced_motion: rep.reduced_motion,
        transition_kind: rep.transition_kind,
        sweep_duration_ms: rep.sweep_duration_ms,
        beam_duration_ms: rep.beam_duration_ms,
        down: rep.down,
        backdrop_animated: rep.backdrop_animated,
        backdrop_time_sec: rep.backdrop_time_sec,
        calm_center_alpha: rep.calm_center_alpha,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluate_theme_spec_matches_test_infra_schema_and_aliases() {
        let report = evaluate_theme_spec(&ThemeEvalRequest::default())
            .expect("default dark theme evaluation succeeds");
        assert_eq!(report.mode, "dark");
        assert_eq!(report.palette_id, "default-dark");
        assert_eq!(report.token_count, 58);
        assert_eq!(report.token_count, report.tokens.len());
        assert_eq!(
            report.tokens.get("--openbot-bg-frame").map(String::as_str),
            Some("#0d0d0d")
        );
        assert_eq!(
            report.tokens.get("--openbot-bg-canvas").map(String::as_str),
            Some("#1a1a1a")
        );
        assert_eq!(
            report.tokens.get("--openbot-accent").map(String::as_str),
            Some("#007cf7")
        );
        assert_eq!(report.chat_background.light, "#fceae8");
        assert_eq!(report.chat_background.dark, "#442321");
        assert_eq!(report.backdrop.scene, "pond");
        assert_eq!(report.backdrop.canonical_scene, "pond");
        assert_eq!(report.backdrop.base_hex, "#0f2426");
        assert_eq!(report.backdrop.cell_px, 6);
        assert!((report.backdrop.calm_center_alpha - 0.55).abs() < 1e-12);
        assert!(report.backdrop.animated);
        assert_eq!(report.backdrop.time_sec, 0.0);
        assert!(report.backdrop.draw_cells > 0);
        assert_eq!(report.transition.kind, "sweep_theme");
        assert_eq!(report.transition.duration_ms, 1200);
        assert!(report.loaded_palettes.is_empty());

        let alias_report = evaluate_theme_spec(&ThemeEvalRequest {
            mode: Some("light".to_string()),
            backdrop: Some("forest".to_string()),
            reduced_motion: true,
            ..ThemeEvalRequest::default()
        })
        .expect("forest alias + reduced motion succeeds");
        assert_eq!(alias_report.mode, "light");
        assert_eq!(alias_report.palette_id, "default-light");
        assert_eq!(alias_report.backdrop.scene, "forest");
        assert_eq!(alias_report.backdrop.canonical_scene, "jellyfish");
        assert_eq!(alias_report.backdrop.base_hex, "#ebf3fa");
        assert!(!alias_report.backdrop.animated);
        assert_eq!(alias_report.backdrop.time_sec, 42.0);
        assert_eq!(alias_report.transition.kind, "instant");
        assert_eq!(alias_report.transition.duration_ms, 0);
    }

    #[test]
    fn persist_flag_and_hot_reload_and_reduced_motion_probes_work() {
        let dir = tempfile::tempdir().expect("tempdir");
        let eval = evaluate_theme_spec(&ThemeEvalRequest {
            mode: Some("light".to_string()),
            data_dir: Some(dir.path().to_path_buf()),
            chat_color: Some("#f75d59".to_string()),
            persist: true,
            ..ThemeEvalRequest::default()
        })
        .expect("persist evaluation succeeds");
        let persisted = eval.persisted_path.expect("persisted path returned");
        assert!(persisted.is_file());

        let hot = probe_theme_hot_reload(Some(dir.path())).expect("hot reload probe succeeds");
        assert!(hot.watcher_triggered);
        assert_eq!(hot.active_canvas, "#1a1b26");
        assert_eq!(hot.rewritten_canvas, "#eff1f5");
        assert!(hot.css_injection_refused);
        assert_eq!(hot.refused_fallback_canvas, "#1a1a1a");
        assert_eq!(hot.restored_canvas, "#1a1b26");

        let reduced = probe_theme_sweep_reduced_motion(true);
        assert_eq!(reduced.transition_kind, "instant");
        assert_eq!(reduced.sweep_duration_ms, 0);
        assert_eq!(reduced.beam_duration_ms, 0);
        assert!(!reduced.backdrop_animated);
        assert_eq!(reduced.backdrop_time_sec, 42.0);
    }
}
