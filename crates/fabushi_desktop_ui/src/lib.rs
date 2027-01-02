#![recursion_limit = "8192"]

pub mod apple_primitives;
pub mod browser_session_dto;
pub mod components;
pub mod dock_avatar_frame;
pub mod entities;
pub mod entities_render;
pub mod formatting_bar;
pub mod i18n;
pub mod modal_surface;
pub mod openbot_stage_chrome;
pub mod platform;
pub mod rich_meta;
pub mod selectable_text;
pub mod syntax_diff_render;
pub mod shared_helpers;
pub mod tdesktop_theme;
pub mod theme;
pub mod ui;
pub mod views_theme;
pub mod webview_occlusion;

pub use i18n::*;
