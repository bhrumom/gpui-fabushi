//! Composer Keybindings and Formatting Shortcuts
//!
//! Upstream C++ Reference:
//! - `Fabushi/SourceFiles/chat_helpers/global_shortcuts.h:L1-L85`
//! - `Fabushi/SourceFiles/chat_helpers/message_field.cpp:L540-L580`
//!
//! Subsystem: chat_helpers, Feature: TCG-N11

use super::input_field::FormattingTag;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerAction {
    SendMessage,
    InsertNewline,
    ApplyFormatting(FormattingTag),
    OpenEditLinkDialog,
    EditLastMessage,
    CancelAction,
    NavigateAutocompleteUp,
    NavigateAutocompleteDown,
    ConfirmAutocomplete,
    ToggleTabbedPanel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyModifier {
    pub ctrl: bool,
    pub cmd: bool,
    pub alt: bool,
    pub shift: bool,
}

impl KeyModifier {
    pub const NONE: Self = Self { ctrl: false, cmd: false, alt: false, shift: false };
    pub const CMD: Self = Self { ctrl: false, cmd: true, alt: false, shift: false };
    pub const SHIFT: Self = Self { ctrl: false, cmd: false, alt: false, shift: true };
    pub const CTRL: Self = Self { ctrl: true, cmd: false, alt: false, shift: false };
}

#[derive(Debug, Clone)]
pub struct GlobalShortcuts {
    pub send_on_enter: bool,
}

impl Default for GlobalShortcuts {
    fn default() -> Self {
        Self {
            send_on_enter: true,
        }
    }
}

impl GlobalShortcuts {
    pub fn new() -> Self {
        Self::default()
    }

}
