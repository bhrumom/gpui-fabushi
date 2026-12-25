#![forbid(unsafe_code)]

//! Pure-Rust, zero-GPUI specification evaluators for Fabushi avatars, themes,
//! and deterministic headless UI probes.
//!
//! Shared between `gpui_telegram_cli` and `gpui_telegram_desktop` so the CLI
//! never pulls the GPUI desktop crate into its dependency graph.

pub mod avatar;
pub mod contracts;
pub mod point_and_chat;
pub(crate) mod std_util;
pub mod theme;
pub mod ui_probe;
pub mod simple_ux;
