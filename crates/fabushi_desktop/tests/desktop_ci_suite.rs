//! Unified CI integration test binary for `fabushi_desktop`.
//!
//! Links the 877K-LOC desktop + GPUI dependency graph ONCE instead of 23 times,
//! cutting peak link memory, target/ci disk footprint, and CI wall-clock time.

#[path = "tdesktop_full_parity_integration_tests.rs"]
mod tdesktop_full_parity_integration_tests;
#[path = "desktop_views_tests.rs"]
mod desktop_views_tests;
#[path = "desktop_text_input_ime_tests.rs"]
mod desktop_text_input_ime_tests;
#[path = "desktop_autoupdate_e2e_tests.rs"]
mod desktop_autoupdate_e2e_tests;
#[path = "hermes_desktop_bugfix_tests.rs"]
mod hermes_desktop_bugfix_tests;
#[path = "remote_control_ui_tests.rs"]
mod remote_control_ui_tests;
#[path = "milestone_1_nav_calls_regression_tests.rs"]
mod milestone_1_nav_calls_regression_tests;
#[path = "community_shell_feed_tests.rs"]
mod community_shell_feed_tests;
#[path = "community_views_full_tests.rs"]
mod community_views_full_tests;
#[path = "bluesky_desktop_ui_e2e.rs"]
mod bluesky_desktop_ui_e2e;
#[path = "openbot_avatar_theme_tests.rs"]
mod openbot_avatar_theme_tests;
#[path = "openbot_ui_fusion_tests.rs"]
mod openbot_ui_fusion_tests;
#[path = "openbot_staged_progress_tests.rs"]
mod openbot_staged_progress_tests;
#[path = "openbot_context_usage_tests.rs"]
mod openbot_context_usage_tests;
#[path = "orca_desktop_m5_tests.rs"]
mod orca_desktop_m5_tests;
#[path = "native_bot_fusion_tests.rs"]
mod native_bot_fusion_tests;
#[path = "openbot_marketplace_alignment_tests.rs"]
mod openbot_marketplace_alignment_tests;
#[path = "muse_apple_ui_alignment_tests.rs"]
mod muse_apple_ui_alignment_tests;
#[path = "browser_sync_and_paste_tests.rs"]
mod browser_sync_and_paste_tests;

#[cfg(target_os = "macos")]
#[path = "auth_wizard_tabs_tests.rs"]
mod auth_wizard_tabs_tests;
#[cfg(target_os = "macos")]
#[path = "dialogs_widget_subsystem_tests.rs"]
mod dialogs_widget_subsystem_tests;
#[cfg(target_os = "macos")]
#[path = "window_themes_subsystem_tests.rs"]
mod window_themes_subsystem_tests;
#[cfg(target_os = "macos")]
#[path = "milestone_3_settings_regression_tests.rs"]
mod milestone_3_settings_regression_tests;
