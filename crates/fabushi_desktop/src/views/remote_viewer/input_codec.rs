//! Keyboard and pointer event normalization for active remote desktop input forwarding.

use gpui::{Modifiers, MouseButton};

/// Returns `true` for the explicit emergency disconnect chord (`Ctrl+Shift+Alt+Q`),
/// ensuring `Escape` can safely pass through to the remote OS when keyboard capture is active.
pub fn is_disconnect_chord(key: &str, mods: Modifiers) -> bool {
    mods.control && mods.shift && mods.alt && key.eq_ignore_ascii_case("q")
}

/// Returns `true` for the interactive keyboard release chord (`Control+Option` on macOS,
/// `Ctrl+Alt` on Windows/Linux) used to release captured keyboard/interactive takeover cleanly
/// without sending stray characters into the controlled application.
pub fn is_keyboard_release_chord(key: &str, mods: Modifiers) -> bool {
    if !mods.control || !mods.alt || mods.platform {
        return false;
    }
    let low = key.trim().to_ascii_lowercase();
    low.is_empty()
        || matches!(
            low.as_str(),
            "control" | "ctrl" | "alt" | "option" | "escape" | "esc"
        )
}

/// Human-readable HUD badge label for the interactive keyboard release chord.
pub fn keyboard_release_chord_hint(is_zh: bool) -> &'static str {
    if cfg!(target_os = "macos") {
        if is_zh {
            "⌃⌥ 释放控制"
        } else {
            "⌃⌥ Release"
        }
    } else if is_zh {
        "Ctrl+Alt 释放控制"
    } else {
        "Ctrl+Alt Release"
    }
}

/// Returns `true` if `key` is a non-printable / control / navigation / function key
/// that must be forwarded directly on keydown rather than waiting for IME text commit.
pub fn is_special_remote_key(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "enter"
            | "return"
            | "backspace"
            | "tab"
            | "escape"
            | "esc"
            | "delete"
            | "insert"
            | "up"
            | "arrowup"
            | "down"
            | "arrowdown"
            | "left"
            | "arrowleft"
            | "right"
            | "arrowright"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
            | "f1"
            | "f2"
            | "f3"
            | "f4"
            | "f5"
            | "f6"
            | "f7"
            | "f8"
            | "f9"
            | "f10"
            | "f11"
            | "f12"
            | "capslock"
            | "space"
    )
}

/// Converts GPUI `Modifiers` into canonical remote key modifier names.
pub fn gpui_modifiers_to_vec(mods: Modifiers) -> Vec<String> {
    let mut out = Vec::with_capacity(4);
    if mods.control {
        out.push("Control".to_string());
    }
    if mods.shift {
        out.push("Shift".to_string());
    }
    if mods.alt {
        out.push("Alt".to_string());
    }
    if mods.platform {
        out.push("Meta".to_string());
    }
    out
}

/// Normalizes GPUI key names into canonical remote host key identifiers understood by `fabushi_remote_engine`.
pub fn normalize_remote_key_name(key: &str) -> String {
    match key.to_ascii_lowercase().as_str() {
        "enter" | "return" => "Return".to_string(),
        "backspace" => "Backspace".to_string(),
        "tab" => "Tab".to_string(),
        "escape" | "esc" => "Escape".to_string(),
        "delete" => "Delete".to_string(),
        "insert" => "Insert".to_string(),
        "space" | " " => "Space".to_string(),
        "up" | "arrowup" => "Up".to_string(),
        "down" | "arrowdown" => "Down".to_string(),
        "left" | "arrowleft" => "Left".to_string(),
        "right" | "arrowright" => "Right".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "pageup" => "PageUp".to_string(),
        "pagedown" => "PageDown".to_string(),
        "f1" => "F1".to_string(),
        "f2" => "F2".to_string(),
        "f3" => "F3".to_string(),
        "f4" => "F4".to_string(),
        "f5" => "F5".to_string(),
        "f6" => "F6".to_string(),
        "f7" => "F7".to_string(),
        "f8" => "F8".to_string(),
        "f9" => "F9".to_string(),
        "f10" => "F10".to_string(),
        "f11" => "F11".to_string(),
        "f12" => "F12".to_string(),
        "capslock" => "CapsLock".to_string(),
        "shift" => "Shift".to_string(),
        "control" | "ctrl" => "Control".to_string(),
        "alt" | "option" => "Alt".to_string(),
        "meta" | "super" | "command" | "platform" => "Meta".to_string(),
        _ => key.to_string(),
    }
}

/// Maps GPUI `MouseButton` to remote pointer protocol button identifier.
pub fn pointer_button_str(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
        MouseButton::Navigate(_) => "left",
    }
}

/// Validates a MAC address (`AA:BB:CC:DD:EE:FF` or `AA-BB-CC-DD-EE-FF`) and rejects broadcast placeholder.
pub fn is_valid_unicast_wol_mac(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let sep = if trimmed.contains(':') {
        ':'
    } else if trimmed.contains('-') {
        '-'
    } else {
        return false;
    };
    let parts: Vec<&str> = trimmed.split(sep).collect();
    if parts.len() != 6 {
        return false;
    }
    let mut all_ff = true;
    let mut all_zero = true;
    for part in parts {
        if part.len() != 2 {
            return false;
        }
        let Ok(byte) = u8::from_str_radix(part, 16) else {
            return false;
        };
        if byte != 0xFF {
            all_ff = false;
        }
        if byte != 0x00 {
            all_zero = false;
        }
    }
    !all_ff && !all_zero
}
