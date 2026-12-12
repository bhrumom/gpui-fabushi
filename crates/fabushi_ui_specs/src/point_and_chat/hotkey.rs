//! Platform-aware global hotkey parsing, canonical serialization, display labels,
//! and OS shortcut conflict detection for Fabushi Point and Chat.

use serde::{Deserialize, Serialize};

/// Platform-aware global hotkey binding specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeySpec {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
    pub key: String,
}

impl HotkeySpec {
    /// Returns the default Point and Chat global hotkey for a target OS (`"macos"`, `"windows"`, `"linux"`).
    pub fn default_for_platform(os: &str) -> Self {
        if os.trim().eq_ignore_ascii_case("macos") {
            Self {
                ctrl: false,
                alt: true,
                shift: false,
                meta: false,
                key: "Space".to_string(),
            }
        } else {
            Self {
                ctrl: false,
                alt: true,
                shift: true,
                meta: false,
                key: "Space".to_string(),
            }
        }
    }

    /// Parses a human- or config-formatted shortcut such as `"Alt+Space"`, `"Alt+Shift+Space"`,
    /// `"Option+Space"`, `"Cmd+Shift+."`, or `"Ctrl+Alt+Space"`.
    pub fn parse(s: &str) -> Result<Self, String> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err("Hotkey specification cannot be empty".to_string());
        }

        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut meta = false;
        let mut key: Option<String> = None;

        for raw_token in trimmed.split('+') {
            let tok = raw_token.trim();
            if tok.is_empty() {
                return Err(format!("Invalid empty token in hotkey '{trimmed}'"));
            }
            let lower = tok.to_ascii_lowercase();
            match lower.as_str() {
                "ctrl" | "control" => ctrl = true,
                "alt" | "opt" | "option" => alt = true,
                "shift" => shift = true,
                "meta" | "cmd" | "command" | "super" | "win" | "windows" => meta = true,
                _ => {
                    let normalized = normalize_hotkey_key(tok)?;
                    if key.is_some() {
                        return Err(format!(
                            "Hotkey '{trimmed}' specifies more than one primary key"
                        ));
                    }
                    key = Some(normalized);
                }
            }
        }

        let Some(primary_key) = key else {
            return Err(format!(
                "Hotkey '{trimmed}' is missing a primary key (e.g. Space, A..Z, F1..F12, .)"
            ));
        };
        if !ctrl && !alt && !shift && !meta {
            return Err(format!(
                "Global hotkey '{trimmed}' must include at least one modifier (Ctrl, Alt/Option, Shift, or Cmd/Super)"
            ));
        }

        Ok(Self {
            ctrl,
            alt,
            shift,
            meta,
            key: primary_key,
        })
    }

    /// Serializes to canonical config form (e.g. `"Alt+Space"`, `"Alt+Shift+Space"`).
    pub fn to_config_string(&self) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(5);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.meta {
            parts.push("Meta");
        }
        parts.push(self.key.as_str());
        parts.join("+")
    }

    /// Formats a platform-idiomatic UI badge label (e.g. `"⌥Space"` on macOS, `"Alt+Shift+Space"` on Windows/Linux).
    pub fn display_label(&self, is_macos: bool) -> String {
        if is_macos {
            let mut out = String::new();
            if self.ctrl {
                out.push('⌃');
            }
            if self.alt {
                out.push('⌥');
            }
            if self.shift {
                out.push('⇧');
            }
            if self.meta {
                out.push('⌘');
            }
            out.push_str(&self.key);
            out
        } else {
            let mut parts: Vec<&str> = Vec::with_capacity(5);
            if self.ctrl {
                parts.push("Ctrl");
            }
            if self.alt {
                parts.push("Alt");
            }
            if self.shift {
                parts.push("Shift");
            }
            if self.meta {
                parts.push("Super");
            }
            parts.push(self.key.as_str());
            parts.join("+")
        }
    }

    /// Returns a human-readable warning when this binding collides with common OS shortcuts.
    pub fn conflict_warning(&self, os: &str) -> Option<&'static str> {
        let os_lower = os.trim().to_ascii_lowercase();
        let is_space = self.key.eq_ignore_ascii_case("Space");
        let is_tab = self.key.eq_ignore_ascii_case("Tab");
        let is_f4 = self.key.eq_ignore_ascii_case("F4");
        let is_q = self.key.eq_ignore_ascii_case("Q");

        match os_lower.as_str() {
            "macos" => {
                if self.meta && !self.ctrl && !self.alt && !self.shift && is_space {
                    Some(
                        "Conflicts with macOS Spotlight (Cmd+Space). Consider Option+Space or Option+Shift+Space.",
                    )
                } else if self.ctrl && !self.alt && !self.shift && !self.meta && is_space {
                    Some("May conflict with macOS Input Source switching (Ctrl+Space).")
                } else if self.meta && !self.ctrl && !self.alt && !self.shift && is_tab {
                    Some("Conflicts with macOS App Switcher (Cmd+Tab).")
                } else if self.meta && !self.ctrl && !self.alt && !self.shift && is_q {
                    Some("Conflicts with macOS Quit shortcut (Cmd+Q).")
                } else {
                    None
                }
            }
            "windows" => {
                if self.alt && !self.ctrl && !self.shift && !self.meta && is_space {
                    Some(
                        "Conflicts with Windows window system menu (Alt+Space). Consider Alt+Shift+Space.",
                    )
                } else if self.alt && !self.ctrl && !self.shift && !self.meta && is_f4 {
                    Some("Conflicts with Windows close-window shortcut (Alt+F4).")
                } else if self.alt && !self.ctrl && !self.shift && !self.meta && is_tab {
                    Some("Conflicts with Windows task switcher (Alt+Tab).")
                } else {
                    None
                }
            }
            _ => {
                if self.alt && !self.ctrl && !self.shift && !self.meta && is_space {
                    Some(
                        "May conflict with desktop window menu (Alt+Space). Consider Alt+Shift+Space.",
                    )
                } else if self.alt && !self.ctrl && !self.shift && !self.meta && is_f4 {
                    Some("Conflicts with desktop close-window shortcut (Alt+F4).")
                } else if self.alt && !self.ctrl && !self.shift && !self.meta && is_tab {
                    Some("Conflicts with desktop window switcher (Alt+Tab).")
                } else {
                    None
                }
            }
        }
    }
}

fn normalize_hotkey_key(raw: &str) -> Result<String, String> {
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "space" | "spacebar" => return Ok("Space".to_string()),
        "period" | "dot" | "." => return Ok(".".to_string()),
        "comma" | "," => return Ok(",".to_string()),
        "slash" | "/" => return Ok("/".to_string()),
        "backslash" | "\\" => return Ok("\\".to_string()),
        "semicolon" | ";" => return Ok(";".to_string()),
        "quote" | "'" => return Ok("'".to_string()),
        "minus" | "-" => return Ok("-".to_string()),
        "equal" | "equals" | "=" => return Ok("=".to_string()),
        "backquote" | "grave" | "`" => return Ok("`".to_string()),
        "[" | "bracketleft" => return Ok("[".to_string()),
        "]" | "bracketright" => return Ok("]".to_string()),
        "tab" => return Ok("Tab".to_string()),
        "enter" | "return" => return Ok("Enter".to_string()),
        "escape" | "esc" => return Ok("Escape".to_string()),
        _ => {}
    }

    if raw.len() == 1 {
        let ch = raw.chars().next().unwrap_or('\0');
        if ch.is_ascii_alphabetic() {
            return Ok(ch.to_ascii_uppercase().to_string());
        }
        if ch.is_ascii_digit() {
            return Ok(ch.to_string());
        }
    }

    if let Some(num_str) = lower.strip_prefix('f') {
        if let Ok(n) = num_str.parse::<u8>() {
            if (1..=12).contains(&n) {
                return Ok(format!("F{n}"));
            }
        }
    }

    Err(format!("Unsupported hotkey key '{raw}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_spec_defaults_parse_roundtrip_and_conflicts() {
        let mac = HotkeySpec::default_for_platform("macos");
        assert_eq!(mac.to_config_string(), "Alt+Space");
        assert_eq!(mac.display_label(true), "⌥Space");
        assert_eq!(mac.conflict_warning("macos"), None);
        assert_eq!(HotkeySpec::parse(&mac.to_config_string()), Ok(mac));

        let win = HotkeySpec::default_for_platform("windows");
        assert_eq!(win.to_config_string(), "Alt+Shift+Space");
        assert_eq!(win.display_label(false), "Alt+Shift+Space");
        assert_eq!(win.conflict_warning("windows"), None);

        let spotlight = HotkeySpec::parse("Cmd+Space").unwrap();
        assert!(spotlight.conflict_warning("macos").is_some());

        let win_sys = HotkeySpec::parse("Alt+Space").unwrap();
        assert!(win_sys.conflict_warning("windows").is_some());

        let custom = HotkeySpec::parse("Cmd+Shift+.").unwrap();
        assert_eq!(custom.display_label(true), "⇧⌘.");
        assert_eq!(custom.to_config_string(), "Shift+Meta+.");

        assert!(HotkeySpec::parse("Space").is_err());
        assert!(HotkeySpec::parse("").is_err());
    }
}
