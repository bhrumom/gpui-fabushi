//! Single-table per-OS [`Keymap`] with user overrides, conflict detection,
//! chord parsing/formatting, and terminal pane scoping (`takes_from_pane`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Target host operating system governing modifier normalization and chord display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HostOs {
    MacOs,
    Linux,
    Windows,
}

impl HostOs {
    /// Returns the compile-time target [`HostOs`].
    #[inline]
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

/// Modifier key bitset supporting platform-primary (`Cmd` on macOS, `Ctrl` on Linux/Windows)
/// as well as raw `Ctrl` (`⌃` on macOS), `Alt`/`Opt`, and `Shift`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Modifiers {
    pub primary: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Modifiers {
    pub const NONE: Self = Self {
        primary: false,
        ctrl: false,
        alt: false,
        shift: false,
    };

    /// Normalizes `primary` vs `ctrl` for `os`: on Linux/Windows `Mod` IS `Ctrl`,
    /// whereas on macOS `Cmd` (`primary`) and `Ctrl` (`ctrl`) are distinct keys.
    #[inline]
    pub const fn normalize_for_os(self, os: HostOs) -> Self {
        match os {
            HostOs::MacOs => self,
            HostOs::Linux | HostOs::Windows => Self {
                primary: self.primary || self.ctrl,
                ctrl: false,
                alt: self.alt,
                shift: self.shift,
            },
        }
    }
}

/// Logical key identifier in a [`KeyChord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum KeyCode {
    Char(char),
    Tab,
    Enter,
    Escape,
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    F(u8),
}

/// Errors produced when parsing a string chord specification.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum KeymapError {
    #[error("empty key chord specification")]
    EmptyChord,
    #[error("missing key token in chord '{input}'")]
    MissingKey { input: String },
    #[error("unknown key or modifier token '{token}' in chord '{input}'")]
    InvalidToken { input: String, token: String },
}

/// Canonical keyboard shortcut chord (`Modifiers` + `KeyCode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct KeyChord {
    pub modifiers: Modifiers,
    pub key: KeyCode,
}

impl KeyChord {
    /// Constructs a [`KeyChord`] with explicit modifiers and key.
    #[inline]
    pub const fn new(modifiers: Modifiers, key: KeyCode) -> Self {
        Self { modifiers, key }
    }

    /// Normalizes this chord's modifiers for `os`.
    #[inline]
    pub const fn normalize_for_os(self, os: HostOs) -> Self {
        Self {
            modifiers: self.modifiers.normalize_for_os(os),
            key: self.key,
        }
    }

    /// Parses a portable chord string (e.g., `"Mod+K"`, `"Cmd+Shift+A"`, `"Ctrl+C"`,
    /// `"Alt+Enter"`, `"Shift+Tab"`, `"Mod+,"`).
    pub fn parse(spec: &str) -> Result<Self, KeymapError> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return Err(KeymapError::EmptyChord);
        }

        let mut modifiers = Modifiers::NONE;
        let mut key: Option<KeyCode> = None;

        for raw_part in trimmed.split('+') {
            let part = raw_part.trim();
            if part.is_empty() {
                return Err(KeymapError::InvalidToken {
                    input: spec.to_string(),
                    token: raw_part.to_string(),
                });
            }
            let lower = part.to_ascii_lowercase();
            match lower.as_str() {
                "mod" | "cmd" | "command" | "meta" | "super" | "⌘" => modifiers.primary = true,
                "ctrl" | "control" | "⌃" => modifiers.ctrl = true,
                "alt" | "opt" | "option" | "⌥" => modifiers.alt = true,
                "shift" | "⇧" => modifiers.shift = true,
                _ => {
                    if key.is_some() {
                        return Err(KeymapError::InvalidToken {
                            input: spec.to_string(),
                            token: part.to_string(),
                        });
                    }
                    key = Some(parse_key_code(part, spec)?);
                }
            }
        }

        let key = key.ok_or_else(|| KeymapError::MissingKey {
            input: spec.to_string(),
        })?;
        Ok(Self { modifiers, key })
    }

    /// Parses a chord string and immediately normalizes it for `os`.
    pub fn parse_for_os(spec: &str, os: HostOs) -> Result<Self, KeymapError> {
        Ok(Self::parse(spec)?.normalize_for_os(os))
    }

    /// Formats this chord into a human-readable platform shortcut string.
    pub fn format(&self, os: HostOs) -> String {
        let norm = self.normalize_for_os(os);
        let key_str = format_key_code(norm.key);
        match os {
            HostOs::MacOs => {
                let mut out = String::new();
                if norm.modifiers.ctrl {
                    out.push('⌃');
                }
                if norm.modifiers.alt {
                    out.push('⌥');
                }
                if norm.modifiers.shift {
                    out.push('⇧');
                }
                if norm.modifiers.primary {
                    out.push('⌘');
                }
                out.push_str(&key_str);
                out
            }
            HostOs::Linux | HostOs::Windows => {
                let mut parts: Vec<&str> = Vec::with_capacity(4);
                if norm.modifiers.primary || norm.modifiers.ctrl {
                    parts.push("Ctrl");
                }
                if norm.modifiers.alt {
                    parts.push("Alt");
                }
                if norm.modifiers.shift {
                    parts.push("Shift");
                }
                let mut out = parts.join("+");
                if !out.is_empty() {
                    out.push('+');
                }
                out.push_str(&key_str);
                out
            }
        }
    }
}

fn parse_key_code(token: &str, full_input: &str) -> Result<KeyCode, KeymapError> {
    let lower = token.to_ascii_lowercase();
    match lower.as_str() {
        "tab" => Ok(KeyCode::Tab),
        "enter" | "return" => Ok(KeyCode::Enter),
        "esc" | "escape" => Ok(KeyCode::Escape),
        "backspace" | "bksp" => Ok(KeyCode::Backspace),
        "delete" | "del" => Ok(KeyCode::Delete),
        "up" | "arrowup" => Ok(KeyCode::Up),
        "down" | "arrowdown" => Ok(KeyCode::Down),
        "left" | "arrowleft" => Ok(KeyCode::Left),
        "right" | "arrowright" => Ok(KeyCode::Right),
        "comma" => Ok(KeyCode::Char(',')),
        "semicolon" => Ok(KeyCode::Char(';')),
        "slash" => Ok(KeyCode::Char('/')),
        "space" => Ok(KeyCode::Char(' ')),
        _ => {
            if let Some(rest) = lower.strip_prefix('f') {
                if let Ok(num) = rest.parse::<u8>() {
                    if (1..=24).contains(&num) {
                        return Ok(KeyCode::F(num));
                    }
                }
            }
            let mut chars = lower.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                return Ok(KeyCode::Char(ch));
            }
            Err(KeymapError::InvalidToken {
                input: full_input.to_string(),
                token: token.to_string(),
            })
        }
    }
}

fn format_key_code(key: KeyCode) -> String {
    match key {
        KeyCode::Char(c) => c.to_ascii_uppercase().to_string(),
        KeyCode::Tab => "Tab".to_string(),
        KeyCode::Enter => "Enter".to_string(),
        KeyCode::Escape => "Esc".to_string(),
        KeyCode::Backspace => "Backspace".to_string(),
        KeyCode::Delete => "Delete".to_string(),
        KeyCode::Up => "Up".to_string(),
        KeyCode::Down => "Down".to_string(),
        KeyCode::Left => "Left".to_string(),
        KeyCode::Right => "Right".to_string(),
        KeyCode::F(n) => format!("F{n}"),
    }
}

/// Core OpenCode keyboard binding identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum KeyBind {
    CommandPalette,
    QuickOpen,
    NewSession,
    AgentCycle,
    AgentCycleBack,
    ModelCycle,
    VariantCycle,
    PromptModeToggle,
    AutoAcceptToggle,
    Interrupt,
    BackgroundTask,
    QueueFirst,
    SteerPrompt,
    FindInTimeline,
    Settings,
    ArchiveSession,
    ConnectProvider,
}

impl KeyBind {
    /// Complete ordered table of all 17 core OpenCode bindings.
    pub const ALL: [Self; 17] = [
        Self::CommandPalette,
        Self::QuickOpen,
        Self::NewSession,
        Self::AgentCycle,
        Self::AgentCycleBack,
        Self::ModelCycle,
        Self::VariantCycle,
        Self::PromptModeToggle,
        Self::AutoAcceptToggle,
        Self::Interrupt,
        Self::BackgroundTask,
        Self::QueueFirst,
        Self::SteerPrompt,
        Self::FindInTimeline,
        Self::Settings,
        Self::ArchiveSession,
        Self::ConnectProvider,
    ];
}

/// Single-table per-OS keymap supporting user overrides, conflict detection,
/// and terminal-pane focus scoping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keymap {
    os: HostOs,
    overrides: BTreeMap<KeyBind, KeyChord>,
}

impl Keymap {
    /// Builds the default keymap for `os` with zero user overrides.
    pub const fn for_os(os: HostOs) -> Self {
        Self {
            os,
            overrides: BTreeMap::new(),
        }
    }

    /// Returns the target [`HostOs`] of this keymap.
    #[inline]
    pub const fn os(&self) -> HostOs {
        self.os
    }

    /// Single authoritative default chord table per [`HostOs`].
    pub const fn default_chord(bind: KeyBind, os: HostOs) -> KeyChord {
        let mod_key = Modifiers {
            primary: true,
            ctrl: false,
            alt: false,
            shift: false,
        };
        let mod_shift = Modifiers {
            primary: true,
            ctrl: false,
            alt: false,
            shift: true,
        };
        let raw_ctrl = Modifiers {
            primary: false,
            ctrl: true,
            alt: false,
            shift: false,
        };
        let alt = Modifiers {
            primary: false,
            ctrl: false,
            alt: true,
            shift: false,
        };
        let shift = Modifiers {
            primary: false,
            ctrl: false,
            alt: false,
            shift: true,
        };

        let raw = match bind {
            KeyBind::CommandPalette => KeyChord::new(mod_key, KeyCode::Char('k')),
            KeyBind::QuickOpen => KeyChord::new(mod_key, KeyCode::Char('o')),
            KeyBind::NewSession => KeyChord::new(mod_key, KeyCode::Char('n')),
            KeyBind::AgentCycle => KeyChord::new(Modifiers::NONE, KeyCode::Tab),
            KeyBind::AgentCycleBack => KeyChord::new(shift, KeyCode::Tab),
            KeyBind::ModelCycle => KeyChord::new(mod_shift, KeyCode::Char('m')),
            KeyBind::VariantCycle => KeyChord::new(mod_shift, KeyCode::Char('v')),
            KeyBind::PromptModeToggle => KeyChord::new(mod_shift, KeyCode::Char('x')),
            KeyBind::AutoAcceptToggle => KeyChord::new(mod_shift, KeyCode::Char('a')),
            KeyBind::Interrupt => KeyChord::new(raw_ctrl, KeyCode::Char('c')),
            KeyBind::BackgroundTask => KeyChord::new(raw_ctrl, KeyCode::Char('b')),
            KeyBind::QueueFirst => KeyChord::new(alt, KeyCode::Enter),
            KeyBind::SteerPrompt => KeyChord::new(mod_key, KeyCode::Enter),
            KeyBind::FindInTimeline => KeyChord::new(mod_key, KeyCode::Char('f')),
            KeyBind::Settings => KeyChord::new(mod_key, KeyCode::Char(',')),
            KeyBind::ArchiveSession => KeyChord::new(mod_shift, KeyCode::Char('s')),
            KeyBind::ConnectProvider => KeyChord::new(mod_shift, KeyCode::Char('p')),
        };
        raw.normalize_for_os(os)
    }

    /// Returns the active (user-overridden or default) chord for `bind`.
    pub fn chord(&self, bind: KeyBind) -> KeyChord {
        self.overrides
            .get(&bind)
            .copied()
            .unwrap_or_else(|| Self::default_chord(bind, self.os))
            .normalize_for_os(self.os)
    }

    /// Formats the active chord for `bind` using this keymap's [`HostOs`].
    pub fn format_binding(&self, bind: KeyBind) -> String {
        self.chord(bind).format(self.os)
    }

    /// Sets a user override for `bind` (normalized for `self.os`).
    pub fn set_override(&mut self, bind: KeyBind, chord: KeyChord) {
        self.overrides.insert(bind, chord.normalize_for_os(self.os));
    }

    /// Clears a user override for `bind`, restoring its default. Returns `true` if overridden.
    pub fn clear_override(&mut self, bind: KeyBind) -> bool {
        self.overrides.remove(&bind).is_some()
    }

    /// Returns all bindings currently mapped to `chord` (after OS normalization).
    pub fn lookup(&self, chord: &KeyChord) -> Vec<KeyBind> {
        let target = chord.normalize_for_os(self.os);
        KeyBind::ALL
            .into_iter()
            .filter(|&b| self.chord(b) == target)
            .collect()
    }

    /// Returns all *other* bindings that would conflict with assigning `chord` to `bind`.
    pub fn conflicts_for(&self, bind: KeyBind, chord: &KeyChord) -> Vec<KeyBind> {
        let target = chord.normalize_for_os(self.os);
        KeyBind::ALL
            .into_iter()
            .filter(|&other| other != bind && self.chord(other) == target)
            .collect()
    }

    /// Returns all chords currently shared by two or more bindings.
    pub fn all_conflicts(&self) -> Vec<(KeyChord, Vec<KeyBind>)> {
        let mut by_chord: BTreeMap<KeyChord, Vec<KeyBind>> = BTreeMap::new();
        for bind in KeyBind::ALL {
            by_chord.entry(self.chord(bind)).or_default().push(bind);
        }
        by_chord
            .into_iter()
            .filter(|(_, binds)| binds.len() > 1)
            .collect()
    }

    /// Terminal-scoping predicate: returns `true` if the shell should intercept
    /// `bind` ahead of the focused pane, or `false` to let the terminal handle it.
    ///
    /// When `in_terminal == true`, terminal-owned controls (`Interrupt` `Ctrl+C`,
    /// `BackgroundTask` `Ctrl+B`, `AgentCycle` `Tab`, `QueueFirst`, `SteerPrompt`,
    /// etc.) yield to the PTY while shell-global chords (`CommandPalette` `Cmd+K`,
    /// `QuickOpen`, `NewSession`, `Settings`, `ConnectProvider`, `ArchiveSession`)
    /// still fire globally unless explicitly remapped onto bare `Ctrl+C`/`Tab`/`Enter`.
    pub fn takes_from_pane(&self, bind: KeyBind, in_terminal: bool) -> bool {
        if !in_terminal {
            return true;
        }
        let is_shell_global = matches!(
            bind,
            KeyBind::CommandPalette
                | KeyBind::QuickOpen
                | KeyBind::NewSession
                | KeyBind::Settings
                | KeyBind::ConnectProvider
                | KeyBind::ArchiveSession
        );
        if !is_shell_global {
            return false;
        }
        let chord = self.chord(bind);
        let is_reserved_pty = matches!(chord.key, KeyCode::Tab | KeyCode::Enter)
            && !chord.modifiers.primary
            && !chord.modifiers.alt
            || (chord.key == KeyCode::Char('c')
                && chord.modifiers.ctrl
                && !chord.modifiers.shift
                && !chord.modifiers.alt);
        !is_reserved_pty
    }
}
