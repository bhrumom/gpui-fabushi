#![recursion_limit = "8192"]

pub use fabushi_desktop_ui::platform;
pub mod app;
pub mod components;
pub use fabushi_desktop_ui::theme;
pub use fabushi_desktop_ui::ui;
pub mod views;

pub use app::{TelegramApp, run_desktop_gui};

pub use fabushi_desktop_ui::i18n;
pub use fabushi_desktop_ui::i18n::*;

pub mod layout;
pub use layout::*;

pub mod window;
pub use window::*;
