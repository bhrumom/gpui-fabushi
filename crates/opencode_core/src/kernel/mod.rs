//! Shell kernel registries, keymap, dialog presets, priority write lanes,
//! and typed [`WireError`] classification (`OC-F04`, `OC-F05`).

pub mod commands;
pub mod dialog;
mod fuzzy;
pub mod keymap;
pub mod overlay;
pub mod wire;

pub use commands::{CommandEntry, CommandMatch, CommandRegistry, fuzzy_score};
pub use dialog::DialogSize;
pub use keymap::{HostOs, KeyBind, KeyChord, KeyCode, Keymap, KeymapError, Modifiers};
pub use overlay::{
    CompiledOverlayStack, EscapeBand, KeyBand, OverlayGraphError, OverlaySpec, OverlayStack,
    VisualLayer,
};
pub use wire::{
    OutboxEntry, OutboxStatus, PriorityWriteRouter, RoutedWrite, WireError, WireKind, WriteLane,
    classify_http_response,
};
