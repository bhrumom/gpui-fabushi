//! Fabushi semantic theme engine (`tokens`, `watcher`, `transitions`, `backdrops`).
//!
//! Pure specification types and evaluators (`evaluate_theme_spec`, `probe_theme_hot_reload`,
//! `probe_theme_sweep_reduced_motion`) are re-exported directly from `fabushi_ui_specs::theme`
//! so desktop and CLI share one canonical source of truth with zero duplication.

pub mod backdrops;
pub mod tokens;
pub mod transitions;
pub mod watched_directory;
pub mod watcher;

pub use backdrops::*;
pub use tokens::*;
pub use transitions::*;
pub use watched_directory::{ChangeListener, WatchedDirectory};
pub use watcher::*;

pub use fabushi_ui_specs::theme::{
    ThemeBackdropEval, ThemeChatBackgroundEval, ThemeEvalReport, ThemeEvalRequest,
    ThemeHotReloadProbeReport, ThemeSweepReducedMotionProbeReport, ThemeTransitionEval,
    evaluate_theme_spec, probe_theme_hot_reload, probe_theme_sweep_reduced_motion,
};
