#[cfg(target_os = "macos")]
pub mod macos_bg;
#[cfg(target_os = "windows")]
pub mod windows_bg;
#[cfg(target_os = "linux")]
pub mod linux_bg;

use crate::error::{EngineResult, RemoteEngineError};
use crate::is_headless_test_env;
use gpui_telegram_proto::remote_control_contracts::DisplayInfoDto;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;

/// Request payload for OS-native single-window background input delivery without stealing focus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WindowBackgroundRequest {
    pub pid: u32,
    pub window_id: u64,
    pub action: String,
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default)]
    pub end_x: Option<i32>,
    #[serde(default)]
    pub end_y: Option<i32>,
    #[serde(default)]
    pub scroll_x: Option<i32>,
    #[serde(default)]
    pub scroll_y: Option<i32>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub modifiers: Vec<String>,
    #[serde(default)]
    pub window_bounds: Option<[i32; 4]>,
}

/// Typed low-latency input event kind for local human takeover of a target window or desktop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HumanTakeoverInputKind {
    MouseMove {
        x: i32,
        y: i32,
        pressed_button: Option<String>,
        modifiers: Vec<String>,
    },
    MouseDown {
        x: i32,
        y: i32,
        button: String,
        click_count: u8,
        modifiers: Vec<String>,
    },
    MouseUp {
        x: i32,
        y: i32,
        button: String,
        click_count: u8,
        modifiers: Vec<String>,
    },
    Scroll {
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
        modifiers: Vec<String>,
    },
    Key {
        action: String,
        key: Option<String>,
        text: Option<String>,
        modifiers: Vec<String>,
    },
}

/// Zero-sleep single-window human takeover input payload routed directly to OS background drivers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowHumanFastInputRequest {
    pub pid: u32,
    pub window_id: u64,
    pub kind: HumanTakeoverInputKind,
    #[serde(default)]
    pub window_bounds: Option<[i32; 4]>,
}

/// Successful background window input delivery metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundInputOutcome {
    pub cursor_pos: Option<(i32, i32)>,
    pub focus_restored: bool,
    pub route: String,
    pub detail: String,
}

/// Honest refusal when a target window/toolkit/OS cannot safely receive background input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundRefusal {
    pub code: String,
    pub reason: String,
    pub recommended_escalation: Option<String>,
}

impl BackgroundRefusal {
    pub fn new(
        code: impl Into<String>,
        reason: impl Into<String>,
        recommended_escalation: Option<impl Into<String>>,
    ) -> Self {
        Self {
            code: code.into(),
            reason: reason.into(),
            recommended_escalation: recommended_escalation.map(Into::into),
        }
    }

    pub fn into_engine_error(self) -> RemoteEngineError {
        RemoteEngineError::background_refusal(
            &self.code,
            &self.reason,
            self.recommended_escalation.as_deref(),
        )
    }
}

/// Logical typing segment used by macOS CGEvent keyboard delivery so UTF-16 payloads stay within
/// the 20-unit `CGEventKeyboardSetUnicodeString` hardware cap (`<= 16` UTF-16 units) and newline/tab
/// characters are emitted as real virtual keycodes (`0x24` Return / `0x30` Tab).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacOsTextSegment {
    Return,
    Tab,
    TextChunk(String),
}

/// Splits arbitrary Unicode text into `<= 16` UTF-16 code unit chunks without splitting surrogate
/// pairs, converting `\r\n`, `\n`, `\r` to [`MacOsTextSegment::Return`] and `\t` to
/// [`MacOsTextSegment::Tab`].
pub fn split_text_for_macos_cgevent(text: &str) -> Vec<MacOsTextSegment> {
    const MAX_UTF16_UNITS_PER_CHUNK: usize = 16;
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut buf_utf16_len = 0usize;
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if !buf.is_empty() {
                    out.push(MacOsTextSegment::TextChunk(std::mem::take(&mut buf)));
                    buf_utf16_len = 0;
                }
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                out.push(MacOsTextSegment::Return);
            }
            '\n' => {
                if !buf.is_empty() {
                    out.push(MacOsTextSegment::TextChunk(std::mem::take(&mut buf)));
                    buf_utf16_len = 0;
                }
                out.push(MacOsTextSegment::Return);
            }
            '\t' => {
                if !buf.is_empty() {
                    out.push(MacOsTextSegment::TextChunk(std::mem::take(&mut buf)));
                    buf_utf16_len = 0;
                }
                out.push(MacOsTextSegment::Tab);
            }
            other => {
                let u16_len = other.len_utf16();
                if buf_utf16_len + u16_len > MAX_UTF16_UNITS_PER_CHUNK && !buf.is_empty() {
                    out.push(MacOsTextSegment::TextChunk(std::mem::take(&mut buf)));
                    buf_utf16_len = 0;
                }
                buf.push(other);
                buf_utf16_len += u16_len;
            }
        }
    }
    if !buf.is_empty() {
        out.push(MacOsTextSegment::TextChunk(buf));
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GamepadStateFrame {
    pub controller_index: u8,
    pub buttons: u32,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MouseActionParams {
    pub action: String,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub dx: Option<i32>,
    pub dy: Option<i32>,
    pub button: Option<String>,
    pub clicks: Option<u8>,
    pub scroll_x: Option<i32>,
    pub scroll_y: Option<i32>,
    pub relative: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardActionParams {
    pub action: String,
    pub text: Option<String>,
    pub key: Option<String>,
    pub modifiers: Vec<String>,
}

/// Computes the effective logical desktop dimensions `(width, height)` for a display descriptor.
pub fn effective_logical_dimensions(display: &DisplayInfoDto) -> (u32, u32) {
    if display.logical_width > 0 && display.logical_height > 0 {
        return (display.logical_width, display.logical_height);
    }
    let scale_x100 = display.scale_factor_x100.max(100);
    if scale_x100 > 100 && display.width > 0 && display.height > 0 {
        let scale = f64::from(scale_x100) / 100.0;
        let lw = (f64::from(display.width) / scale).round().max(1.0) as u32;
        let lh = (f64::from(display.height) / scale).round().max(1.0) as u32;
        return (lw, lh);
    }
    (display.width.max(1), display.height.max(1))
}

/// Maps normalized viewport coordinates `(nx, ny)` in `[0.0, 1.0]` to host desktop logical
/// coordinates `(x, y)` on `display`, honoring `(origin_x, origin_y)` and Retina/DPI scaling.
pub fn map_normalized_to_display(display: &DisplayInfoDto, nx: f32, ny: f32) -> (i32, i32) {
    let cx = if nx.is_finite() { nx.clamp(0.0, 1.0) } else { 0.0 };
    let cy = if ny.is_finite() { ny.clamp(0.0, 1.0) } else { 0.0 };
    let (logical_w, logical_h) = effective_logical_dimensions(display);
    let max_x = f64::from(logical_w.saturating_sub(1));
    let max_y = f64::from(logical_h.saturating_sub(1));
    let x = display.origin_x.saturating_add((f64::from(cx) * max_x).round() as i32);
    let y = display.origin_y.saturating_add((f64::from(cy) * max_y).round() as i32);
    (x, y)
}

/// Complete macOS HIToolbox Carbon (`kVK_*`) virtual keycode lookup table covering ANSI letters,
/// digits, punctuation, modifiers (`Command`/`Meta`/`Super`/`Shift`/`Control`/`Option`),
/// navigation keys, and `F1`–`F20`.
pub fn macos_virtual_keycode(raw: &str) -> Option<u16> {
    if raw == " " {
        return Some(0x31);
    }
    let key = raw.trim().to_ascii_lowercase();
    Some(match key.as_str() {
        // ANSI Letters
        "a" | "keya" => 0x00,
        "s" | "keys" => 0x01,
        "d" | "keyd" => 0x02,
        "f" | "keyf" => 0x03,
        "h" | "keyh" => 0x04,
        "g" | "keyg" => 0x05,
        "z" | "keyz" => 0x06,
        "x" | "keyx" => 0x07,
        "c" | "keyc" => 0x08,
        "v" | "keyv" => 0x09,
        "b" | "keyb" => 0x0B,
        "q" | "keyq" => 0x0C,
        "w" | "keyw" => 0x0D,
        "e" | "keye" => 0x0E,
        "r" | "keyr" => 0x0F,
        "y" | "keyy" => 0x10,
        "t" | "keyt" => 0x11,
        "o" | "keyo" => 0x1F,
        "u" | "keyu" => 0x20,
        "i" | "keyi" => 0x22,
        "p" | "keyp" => 0x23,
        "l" | "keyl" => 0x25,
        "j" | "keyj" => 0x26,
        "k" | "keyk" => 0x28,
        "n" | "keyn" => 0x2D,
        "m" | "keym" => 0x2E,
        // ANSI Digits
        "1" | "digit1" | "!" => 0x12,
        "2" | "digit2" | "@" => 0x13,
        "3" | "digit3" | "#" => 0x14,
        "4" | "digit4" | "$" => 0x15,
        "6" | "digit6" | "^" => 0x16,
        "5" | "digit5" | "%" => 0x17,
        "9" | "digit9" | "(" => 0x19,
        "7" | "digit7" | "&" => 0x1A,
        "8" | "digit8" | "*" => 0x1C,
        "0" | "digit0" | ")" => 0x1D,
        // ANSI Punctuation
        "=" | "+" | "equal" | "plus" => 0x18,
        "-" | "_" | "minus" | "underscore" => 0x1B,
        "]" | "}" | "bracketright" | "rightbracket" => 0x1E,
        "[" | "{" | "bracketleft" | "leftbracket" => 0x21,
        "'" | "\"" | "quote" | "apostrophe" => 0x27,
        ";" | ":" | "semicolon" => 0x29,
        "\\" | "|" | "backslash" => 0x2A,
        "," | "<" | "comma" => 0x2B,
        "/" | "?" | "slash" => 0x2C,
        "." | ">" | "period" => 0x2F,
        "`" | "~" | "grave" | "backquote" | "tilde" => 0x32,
        // Modifiers
        "cmd" | "command" | "meta" | "super" | "metaleft" | "commandleft" | "osleft" => 0x37,
        "metaright" | "commandright" | "osright" => 0x36,
        "shift" | "shiftleft" => 0x38,
        "shiftright" => 0x3C,
        "capslock" => 0x39,
        "alt" | "option" | "altleft" | "optionleft" => 0x3A,
        "altright" | "optionright" => 0x3D,
        "ctrl" | "control" | "controlleft" => 0x3B,
        "controlright" => 0x3E,
        "fn" | "function" => 0x3F,
        // Editing & Navigation
        "return" | "enter" | "numpadenter" => 0x24,
        "tab" => 0x30,
        "space" | " " => 0x31,
        "backspace" => 0x33,
        "escape" | "esc" => 0x35,
        "help" | "insert" => 0x72,
        "home" => 0x73,
        "pageup" => 0x74,
        "delete" | "forwarddelete" => 0x75,
        "end" => 0x77,
        "pagedown" => 0x79,
        "left" | "arrowleft" => 0x7B,
        "right" | "arrowright" => 0x7C,
        "down" | "arrowdown" => 0x7D,
        "up" | "arrowup" => 0x7E,
        // Function Keys F1-F20
        "f1" => 0x7A,
        "f2" => 0x78,
        "f3" => 0x63,
        "f4" => 0x76,
        "f5" => 0x60,
        "f6" => 0x61,
        "f7" => 0x62,
        "f8" => 0x64,
        "f9" => 0x65,
        "f10" => 0x6D,
        "f11" => 0x67,
        "f12" => 0x6F,
        "f13" => 0x69,
        "f14" => 0x6B,
        "f15" => 0x71,
        "f16" => 0x6A,
        "f17" => 0x40,
        "f18" => 0x4F,
        "f19" => 0x50,
        "f20" => 0x5A,
        _ => return None,
    })
}

/// Maps a printable ASCII character to `(macos_virtual_keycode, needs_shift)` so macOS foreground
/// typing emits real ANSI virtual keycodes with Shift flags instead of `keycode = 0`.
pub fn macos_ascii_char_keycode(ch: char) -> Option<(u16, bool)> {
    if ch == ' ' {
        return Some((0x31, false));
    }
    let shifted = ch.is_ascii_uppercase()
        || matches!(
            ch,
            '!' | '@'
                | '#'
                | '$'
                | '%'
                | '^'
                | '&'
                | '*'
                | '('
                | ')'
                | '_'
                | '+'
                | '{'
                | '}'
                | '|'
                | ':'
                | '"'
                | '<'
                | '>'
                | '?'
                | '~'
        );
    let mut buf = [0u8; 4];
    let s = ch.encode_utf8(&mut buf);
    let code = macos_virtual_keycode(s)?;
    Some((code, shifted))
}

/// Returns `true` when `raw` names a standalone modifier key.
pub fn is_modifier_key(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "cmd"
            | "command"
            | "meta"
            | "super"
            | "metaleft"
            | "metaright"
            | "commandleft"
            | "commandright"
            | "osleft"
            | "osright"
            | "shift"
            | "shiftleft"
            | "shiftright"
            | "alt"
            | "option"
            | "altleft"
            | "altright"
            | "optionleft"
            | "optionright"
            | "ctrl"
            | "control"
            | "controlleft"
            | "controlright"
            | "capslock"
    )
}

fn normalize_mouse_action(action: &str, button: Option<&str>) -> (String, Option<String>) {
    let act = action.trim().to_ascii_lowercase();
    match act.as_str() {
        "mouse_move" | "move" => ("move".into(), button.map(ToString::to_string)),
        "mouse_down" | "down" => ("down".into(), button.map(ToString::to_string)),
        "mouse_up" | "up" => ("up".into(), button.map(ToString::to_string)),
        "left_click" | "click" => ("click".into(), button.map(ToString::to_string)),
        "right_click" => ("click".into(), Some("right".into())),
        "middle_click" => ("click".into(), Some("middle".into())),
        "double_click" => ("double_click".into(), button.map(ToString::to_string)),
        "scroll" | "scroll_wheel" => ("scroll".into(), button.map(ToString::to_string)),
        other => (other.to_string(), button.map(ToString::to_string)),
    }
}

pub trait NativeInputBackend: Send + Sync {
    fn execute_mouse(&self, params: &MouseActionParams) -> EngineResult<()>;
    fn execute_keyboard(&self, params: &KeyboardActionParams) -> EngineResult<()>;
    fn set_relative_mouse(&self, enabled: bool) -> EngineResult<()>;
    fn inject_gamepad(&self, frame: &GamepadStateFrame) -> EngineResult<()>;
    fn release_all_modifiers(&self) -> EngineResult<()>;
    fn is_available(&self) -> bool {
        true
    }
    /// Optional backend override for single-window background input delivery (used by
    /// headless/mock tests and custom backends). Returning `None` delegates to the OS driver.
    fn execute_window_background(
        &self,
        _req: &WindowBackgroundRequest,
    ) -> Option<Result<BackgroundInputOutcome, BackgroundRefusal>> {
        None
    }
    /// Optional backend override for zero-sleep single-window human takeover input delivery.
    /// Returning `None` delegates to the OS driver.
    fn execute_window_background_human_fast(
        &self,
        _req: &WindowHumanFastInputRequest,
    ) -> Option<Result<BackgroundInputOutcome, BackgroundRefusal>> {
        None
    }
}

#[derive(Debug, Default)]
pub struct HeadlessInputBackend {
    held_modifiers: Mutex<HashSet<String>>,
}

impl HeadlessInputBackend {
    pub fn held_modifiers_snapshot(&self) -> Vec<String> {
        let mut out: Vec<String> = self.held_modifiers.lock().iter().cloned().collect();
        out.sort();
        out
    }
}

fn execute_headless_window_human_fast(
    req: &WindowHumanFastInputRequest,
) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
    if req.pid == 0 && req.window_id == 0 {
        return Err(BackgroundRefusal::new(
            "invalid_argument",
            "human fast background input requires a non-zero pid or window_id",
            None::<String>,
        ));
    }
    let origin = req.window_bounds.map(|b| (b[0], b[1])).unwrap_or((0, 0));
    let (cursor_pos, route, detail) = match &req.kind {
        HumanTakeoverInputKind::MouseMove {
            x,
            y,
            pressed_button,
            ..
        } => {
            let pos = (origin.0.saturating_add(*x), origin.1.saturating_add(*y));
            let kind = if pressed_button
                .as_deref()
                .is_some_and(|b| !b.trim().is_empty())
            {
                "drag"
            } else {
                "move"
            };
            (
                Some(pos),
                format!("headless_human_fast_{kind}"),
                format!(
                    "executed headless fast {kind} (pid={}, window_id={}) at ({}, {})",
                    req.pid, req.window_id, pos.0, pos.1
                ),
            )
        }
        HumanTakeoverInputKind::MouseDown {
            x,
            y,
            button,
            click_count,
            ..
        } => {
            let pos = (origin.0.saturating_add(*x), origin.1.saturating_add(*y));
            (
                Some(pos),
                "headless_human_fast_mouse_down".to_string(),
                format!(
                    "executed headless fast mouse_down ({button}, clicks={}) at ({}, {})",
                    (*click_count).max(1),
                    pos.0,
                    pos.1
                ),
            )
        }
        HumanTakeoverInputKind::MouseUp {
            x,
            y,
            button,
            click_count,
            ..
        } => {
            let pos = (origin.0.saturating_add(*x), origin.1.saturating_add(*y));
            (
                Some(pos),
                "headless_human_fast_mouse_up".to_string(),
                format!(
                    "executed headless fast mouse_up ({button}, clicks={}) at ({}, {})",
                    (*click_count).max(1),
                    pos.0,
                    pos.1
                ),
            )
        }
        HumanTakeoverInputKind::Scroll { x, y, dx, dy, .. } => {
            let pos = (origin.0.saturating_add(*x), origin.1.saturating_add(*y));
            (
                Some(pos),
                "headless_human_fast_scroll".to_string(),
                format!(
                    "executed headless fast scroll ({dx}, {dy}) at ({}, {})",
                    pos.0, pos.1
                ),
            )
        }
        HumanTakeoverInputKind::Key {
            action, key, text, ..
        } => {
            let act = action.trim();
            if act.is_empty() && key.is_none() && text.is_none() {
                return Err(BackgroundRefusal::new(
                    "invalid_argument",
                    "human fast key input requires action, key, or text",
                    None::<String>,
                ));
            }
            (
                None,
                "headless_human_fast_key".to_string(),
                format!(
                    "executed headless fast key action='{act}' key={key:?} (pid={}, window_id={})",
                    req.pid, req.window_id
                ),
            )
        }
    };
    Ok(BackgroundInputOutcome {
        cursor_pos,
        focus_restored: false,
        route,
        detail,
    })
}

fn execute_headless_window_background(
    req: &WindowBackgroundRequest,
) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
    let act = req.action.trim().to_ascii_lowercase();
    if act.is_empty() {
        return Err(BackgroundRefusal::new(
            "invalid_argument",
            "background window action must not be empty",
            None::<String>,
        ));
    }
    let supported = matches!(
        act.as_str(),
        "click"
            | "left_click"
            | "right_click"
            | "middle_click"
            | "double_click"
            | "move"
            | "hover"
            | "mouse_move"
            | "move_cursor"
            | "down"
            | "mouse_down"
            | "up"
            | "mouse_up"
            | "drag"
            | "scroll"
            | "scroll_wheel"
            | "type"
            | "type_string"
            | "text"
            | "key"
            | "key_press"
            | "press"
            | "hotkey"
            | "key_down"
            | "key_up"
            | "release_all"
    );
    if !supported {
        return Err(BackgroundRefusal::new(
            "background_unavailable",
            format!("unsupported background window action '{act}'"),
            Some("foreground"),
        ));
    }
    let origin = req.window_bounds.map(|b| (b[0], b[1])).unwrap_or((0, 0));
    let local_pos = match (req.end_x, req.end_y) {
        (Some(ex), Some(ey)) if act == "drag" => Some((ex, ey)),
        _ => req.x.zip(req.y),
    };
    let cursor_pos = local_pos.map(|(lx, ly)| (origin.0.saturating_add(lx), origin.1.saturating_add(ly)));
    Ok(BackgroundInputOutcome {
        cursor_pos,
        focus_restored: false,
        route: "headless_window_background".to_string(),
        detail: format!(
            "executed headless background window action '{act}' (pid={}, window_id={})",
            req.pid, req.window_id
        ),
    })
}

impl NativeInputBackend for HeadlessInputBackend {
    fn execute_mouse(&self, params: &MouseActionParams) -> EngineResult<()> {
        let (norm, _) = normalize_mouse_action(&params.action, params.button.as_deref());
        match norm.as_str() {
            "move" | "down" | "up" | "drag" | "click" | "double_click" | "scroll" => Ok(()),
            "" => Err(RemoteEngineError::InvalidArgument("mouse action empty".into())),
            other => Err(RemoteEngineError::InvalidArgument(format!(
                "unsupported mouse action '{other}'"
            ))),
        }
    }

    fn execute_keyboard(&self, params: &KeyboardActionParams) -> EngineResult<()> {
        let act = params.action.trim().to_ascii_lowercase();
        if act.is_empty() {
            return Err(RemoteEngineError::InvalidArgument("keyboard action empty".into()));
        }
        match act.as_str() {
            "release_all" => self.release_all_modifiers(),
            "type" => Ok(()),
            "down" => {
                if let Some(k) = params.key.as_deref().filter(|k| is_modifier_key(k)) {
                    self.held_modifiers.lock().insert(k.trim().to_ascii_lowercase());
                }
                Ok(())
            }
            "up" => {
                if let Some(k) = params.key.as_deref().filter(|k| is_modifier_key(k)) {
                    self.held_modifiers.lock().remove(&k.trim().to_ascii_lowercase());
                }
                Ok(())
            }
            "press" | "hotkey" => Ok(()),
            other => Err(RemoteEngineError::InvalidArgument(format!(
                "unsupported keyboard action '{other}'"
            ))),
        }
    }

    fn set_relative_mouse(&self, _enabled: bool) -> EngineResult<()> {
        Ok(())
    }

    fn inject_gamepad(&self, _frame: &GamepadStateFrame) -> EngineResult<()> {
        Ok(())
    }

    fn release_all_modifiers(&self) -> EngineResult<()> {
        self.held_modifiers.lock().clear();
        Ok(())
    }

    fn execute_window_background(
        &self,
        req: &WindowBackgroundRequest,
    ) -> Option<Result<BackgroundInputOutcome, BackgroundRefusal>> {
        Some(execute_headless_window_background(req))
    }

    fn execute_window_background_human_fast(
        &self,
        req: &WindowHumanFastInputRequest,
    ) -> Option<Result<BackgroundInputOutcome, BackgroundRefusal>> {
        Some(execute_headless_window_human_fast(req))
    }
}

/// Fail-closed backend used in production whenever the native OS HID driver cannot initialize.
#[derive(Debug)]
pub struct UnavailableInputBackend {
    reason: String,
}

impl UnavailableInputBackend {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl NativeInputBackend for UnavailableInputBackend {
    fn execute_mouse(&self, _params: &MouseActionParams) -> EngineResult<()> {
        Err(RemoteEngineError::Unavailable(self.reason.clone()))
    }

    fn execute_keyboard(&self, _params: &KeyboardActionParams) -> EngineResult<()> {
        Err(RemoteEngineError::Unavailable(self.reason.clone()))
    }

    fn set_relative_mouse(&self, _enabled: bool) -> EngineResult<()> {
        Err(RemoteEngineError::Unavailable(self.reason.clone()))
    }

    fn inject_gamepad(&self, _frame: &GamepadStateFrame) -> EngineResult<()> {
        Err(RemoteEngineError::Unavailable(self.reason.clone()))
    }

    fn release_all_modifiers(&self) -> EngineResult<()> {
        Err(RemoteEngineError::Unavailable(self.reason.clone()))
    }

    fn is_available(&self) -> bool {
        false
    }

    fn execute_window_background(
        &self,
        _req: &WindowBackgroundRequest,
    ) -> Option<Result<BackgroundInputOutcome, BackgroundRefusal>> {
        Some(Err(BackgroundRefusal::new(
            "background_unavailable",
            self.reason.clone(),
            Some("foreground"),
        )))
    }

    fn execute_window_background_human_fast(
        &self,
        _req: &WindowHumanFastInputRequest,
    ) -> Option<Result<BackgroundInputOutcome, BackgroundRefusal>> {
        Some(Err(BackgroundRefusal::new(
            "background_unavailable",
            self.reason.clone(),
            Some("foreground"),
        )))
    }
}

#[cfg(target_os = "macos")]
mod macos_input {
    use super::*;
    use core_graphics::event::{
        CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField,
        ScrollEventUnit,
    };
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use core_graphics::geometry::CGPoint;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn CGAssociateMouseAndMouseCursorPosition(connected: i32) -> i32;
    }

    pub struct MacOsCgEventBackend {
        active_flags: Mutex<CGEventFlags>,
    }

    impl MacOsCgEventBackend {
        pub fn new() -> Self {
            Self {
                active_flags: Mutex::new(CGEventFlags::empty()),
            }
        }

        fn ensure_ax() -> EngineResult<()> {
            if !unsafe { AXIsProcessTrusted() } {
                return Err(RemoteEngineError::PermissionDenied(
                    "Accessibility permission required in System Settings > Privacy & Security"
                        .to_string(),
                ));
            }
            Ok(())
        }

        fn source() -> EngineResult<CGEventSource> {
            CGEventSource::new(CGEventSourceStateID::HIDSystemState).map_err(|_| {
                RemoteEngineError::Other("failed to create CGEventSource".to_string())
            })
        }

        fn current_cursor() -> EngineResult<CGPoint> {
            CGEvent::new(Self::source()?)
                .map(|ev| ev.location())
                .map_err(|_| RemoteEngineError::Other("failed to query cursor location".into()))
        }

        fn parse_button(btn: Option<&str>) -> CGMouseButton {
            match btn.unwrap_or("left").to_ascii_lowercase().as_str() {
                "right" => CGMouseButton::Right,
                "middle" | "center" => CGMouseButton::Center,
                _ => CGMouseButton::Left,
            }
        }

        fn mouse_event_types(btn: CGMouseButton) -> (CGEventType, CGEventType, CGEventType) {
            match btn {
                CGMouseButton::Left => (
                    CGEventType::LeftMouseDown,
                    CGEventType::LeftMouseDragged,
                    CGEventType::LeftMouseUp,
                ),
                CGMouseButton::Right => (
                    CGEventType::RightMouseDown,
                    CGEventType::RightMouseDragged,
                    CGEventType::RightMouseUp,
                ),
                CGMouseButton::Center => (
                    CGEventType::OtherMouseDown,
                    CGEventType::OtherMouseDragged,
                    CGEventType::OtherMouseUp,
                ),
            }
        }

        const CG_EVENT_FIELD_SOURCE_USER_DATA: u32 = 42;

        #[inline]
        fn tag_event(ev: &CGEvent) {
            ev.set_integer_value_field(
                Self::CG_EVENT_FIELD_SOURCE_USER_DATA,
                crate::input_arbiter::FABUSHI_EVENT_TAG,
            );
        }

        fn ensure_not_secure_input() -> EngineResult<()> {
            if crate::macos_permissions::is_secure_event_input_enabled() {
                return Err(RemoteEngineError::background_refusal(
                    "secure_input_active",
                    "macOS Secure Event Input is currently active (e.g. password field or Keychain); refusing keyboard synthesis",
                    None,
                ));
            }
            Ok(())
        }

        fn post_mouse(
            ev_type: CGEventType,
            pos: CGPoint,
            btn: CGMouseButton,
            clicks: Option<u8>,
            delta: Option<(i32, i32)>,
        ) -> EngineResult<()> {
            let ev = CGEvent::new_mouse_event(Self::source()?, ev_type, pos, btn)
                .map_err(|_| RemoteEngineError::Other("failed to create CGEvent mouse".into()))?;
            Self::tag_event(&ev);
            if let Some(c) = clicks {
                ev.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, i64::from(c));
            }
            if let Some((dx, dy)) = delta {
                ev.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, i64::from(dx));
                ev.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, i64::from(dy));
            }
            ev.post(CGEventTapLocation::HID);
            Ok(())
        }

        fn flag_for_modifier(m: &str) -> CGEventFlags {
            match m.trim().to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "controlleft" | "controlright" => {
                    CGEventFlags::CGEventFlagControl
                }
                "alt" | "option" | "altleft" | "altright" | "optionleft" | "optionright" => {
                    CGEventFlags::CGEventFlagAlternate
                }
                "shift" | "shiftleft" | "shiftright" => CGEventFlags::CGEventFlagShift,
                "cmd" | "command" | "meta" | "super" | "metaleft" | "metaright"
                | "commandleft" | "commandright" | "osleft" | "osright" => {
                    CGEventFlags::CGEventFlagCommand
                }
                "capslock" => CGEventFlags::CGEventFlagAlphaShift,
                _ => CGEventFlags::empty(),
            }
        }

        fn modifier_flags(mods: &[String]) -> CGEventFlags {
            let mut flags = CGEventFlags::empty();
            for m in mods {
                flags |= Self::flag_for_modifier(m);
            }
            flags
        }

        fn post_flags_changed(code: u16, flags: CGEventFlags) -> EngineResult<()> {
            let ev = CGEvent::new_keyboard_event(Self::source()?, code, !flags.is_empty())
                .map_err(|_| RemoteEngineError::Other("CGEvent flags_changed failed".into()))?;
            Self::tag_event(&ev);
            ev.set_type(CGEventType::FlagsChanged);
            ev.set_flags(flags);
            ev.post(CGEventTapLocation::HID);
            Ok(())
        }
    }

    impl NativeInputBackend for MacOsCgEventBackend {
        fn execute_mouse(&self, params: &MouseActionParams) -> EngineResult<()> {
            Self::ensure_ax()?;
            let (norm_action, effective_btn) =
                normalize_mouse_action(&params.action, params.button.as_deref());
            let btn = Self::parse_button(effective_btn.as_deref());
            let (down_ev, drag_ev, up_ev) = Self::mouse_event_types(btn);
            let cur = Self::current_cursor()?;
            let pos = if params.relative {
                CGPoint::new(
                    cur.x + f64::from(params.dx.unwrap_or(0)),
                    cur.y + f64::from(params.dy.unwrap_or(0)),
                )
            } else {
                match (params.x, params.y) {
                    (Some(x), Some(y)) => CGPoint::new(f64::from(x), f64::from(y)),
                    _ => cur,
                }
            };
            let delta = if params.relative {
                Some((params.dx.unwrap_or(0), params.dy.unwrap_or(0)))
            } else {
                None
            };

            match norm_action.as_str() {
                "move" => Self::post_mouse(CGEventType::MouseMoved, pos, btn, None, delta),
                "down" => {
                    if !params.relative && params.x.is_some() && params.y.is_some() {
                        Self::post_mouse(CGEventType::MouseMoved, pos, btn, None, None)?;
                    }
                    Self::post_mouse(down_ev, pos, btn, Some(params.clicks.unwrap_or(1).clamp(1, 3)), delta)
                }
                "up" => Self::post_mouse(up_ev, pos, btn, Some(params.clicks.unwrap_or(1).clamp(1, 3)), delta),
                "drag" => Self::post_mouse(drag_ev, pos, btn, Some(1), delta),
                "click" | "double_click" => {
                    let pacing = crate::input_pacing::InputPacingConfig::from_env();
                    let count = if norm_action == "double_click" {
                        2
                    } else {
                        params.clicks.unwrap_or(1).clamp(1, 3)
                    };
                    Self::post_mouse(CGEventType::MouseMoved, pos, btn, None, delta)?;
                    crate::input_pacing::pace_sleep_blocking(pacing.mouse_primer_duration());
                    for idx in 1..=count {
                        Self::post_mouse(down_ev, pos, btn, Some(idx), None)?;
                        crate::input_pacing::pace_sleep_blocking(pacing.click_gap_duration());
                        Self::post_mouse(up_ev, pos, btn, Some(idx), None)?;
                        if idx < count {
                            crate::input_pacing::pace_sleep_blocking(
                                pacing.multi_click_gap_duration(),
                            );
                        }
                    }
                    Ok(())
                }
                "scroll" => {
                    if !params.relative && params.x.is_some() && params.y.is_some() {
                        Self::post_mouse(CGEventType::MouseMoved, pos, btn, None, None)?;
                    }
                    let ev = CGEvent::new_scroll_event(
                        Self::source()?,
                        ScrollEventUnit::LINE,
                        2,
                        params.scroll_y.unwrap_or(0),
                        params.scroll_x.unwrap_or(0),
                        0,
                    )
                    .map_err(|_| RemoteEngineError::Other("failed to create scroll event".into()))?;
                    Self::tag_event(&ev);
                    ev.post(CGEventTapLocation::HID);
                    Ok(())
                }
                other => Err(RemoteEngineError::InvalidArgument(format!(
                    "unsupported mouse action '{other}'"
                ))),
            }
        }

        fn execute_keyboard(&self, params: &KeyboardActionParams) -> EngineResult<()> {
            Self::ensure_ax()?;
            let action_lc = params.action.trim().to_ascii_lowercase();
            if action_lc != "release_all" {
                Self::ensure_not_secure_input()?;
            }
            match action_lc.as_str() {
                "release_all" => self.release_all_modifiers(),
                "type" => {
                    let text = params.text.as_deref().unwrap_or("");
                    if crate::input_pacing::needs_clipboard_paste(text) {
                        let pacing = crate::input_pacing::InputPacingConfig::from_env();
                        let clip = crate::clipboard::ClipboardSyncEngine::new("fabushi-input");
                        let paste_attempt = crate::input_pacing::paste_text_via_clipboard_guarded(
                            &clip,
                            text,
                            pacing.clipboard_restore_duration(),
                            || {
                                self.execute_keyboard(&KeyboardActionParams {
                                    action: "hotkey".to_string(),
                                    text: None,
                                    key: Some("v".to_string()),
                                    modifiers: vec!["cmd".to_string()],
                                })
                            },
                        );
                        if paste_attempt.is_ok() {
                            return Ok(());
                        }
                    }
                    for segment in split_text_for_macos_cgevent(text) {
                        match segment {
                            MacOsTextSegment::Return => {
                                let char_gap = std::time::Duration::from_millis(4);
                                let down =
                                    CGEvent::new_keyboard_event(Self::source()?, 0x24, true)
                                        .map_err(|_| {
                                            RemoteEngineError::Other(
                                                "CGEvent Return key down failed".into(),
                                            )
                                        })?;
                                Self::tag_event(&down);
                                down.set_flags(CGEventFlags::CGEventFlagNull);
                                down.post(CGEventTapLocation::HID);
                                crate::input_pacing::pace_sleep_blocking(char_gap);
                                let up =
                                    CGEvent::new_keyboard_event(Self::source()?, 0x24, false)
                                        .map_err(|_| {
                                            RemoteEngineError::Other(
                                                "CGEvent Return key up failed".into(),
                                            )
                                        })?;
                                Self::tag_event(&up);
                                up.set_flags(CGEventFlags::CGEventFlagNull);
                                up.post(CGEventTapLocation::HID);
                                crate::input_pacing::pace_sleep_blocking(char_gap);
                            }
                            MacOsTextSegment::Tab => {
                                let char_gap = std::time::Duration::from_millis(4);
                                let down =
                                    CGEvent::new_keyboard_event(Self::source()?, 0x30, true)
                                        .map_err(|_| {
                                            RemoteEngineError::Other(
                                                "CGEvent Tab key down failed".into(),
                                            )
                                        })?;
                                Self::tag_event(&down);
                                down.set_flags(CGEventFlags::CGEventFlagNull);
                                down.post(CGEventTapLocation::HID);
                                crate::input_pacing::pace_sleep_blocking(char_gap);
                                let up =
                                    CGEvent::new_keyboard_event(Self::source()?, 0x30, false)
                                        .map_err(|_| {
                                            RemoteEngineError::Other(
                                                "CGEvent Tab key up failed".into(),
                                            )
                                        })?;
                                Self::tag_event(&up);
                                up.set_flags(CGEventFlags::CGEventFlagNull);
                                up.post(CGEventTapLocation::HID);
                                crate::input_pacing::pace_sleep_blocking(char_gap);
                            }
                            MacOsTextSegment::TextChunk(chunk) => {
                                let char_gap = std::time::Duration::from_millis(4);
                                let mut single_buf = [0u8; 4];
                                for ch in chunk.chars() {
                                    let s = ch.encode_utf8(&mut single_buf);
                                    let (code, flags) =
                                        if let Some((dyn_vk, dyn_flags)) =
                                            crate::macos_permissions::resolve_dynamic_macos_keycode(ch)
                                        {
                                            (
                                                dyn_vk,
                                                CGEventFlags::from_bits_truncate(dyn_flags),
                                            )
                                        } else {
                                            match macos_ascii_char_keycode(ch) {
                                                Some((vk, true)) => {
                                                    (vk, CGEventFlags::CGEventFlagShift)
                                                }
                                                Some((vk, false)) => {
                                                    (vk, CGEventFlags::CGEventFlagNull)
                                                }
                                                None => (0u16, CGEventFlags::CGEventFlagNull),
                                            }
                                        };
                                    let down = CGEvent::new_keyboard_event(Self::source()?, code, true)
                                        .map_err(|_| {
                                            RemoteEngineError::Other("CGEvent keyboard failed".into())
                                        })?;
                                    Self::tag_event(&down);
                                    down.set_string(s);
                                    down.set_flags(flags);
                                    down.post(CGEventTapLocation::HID);
                                    crate::input_pacing::pace_sleep_blocking(char_gap);
                                    let up = CGEvent::new_keyboard_event(Self::source()?, code, false)
                                        .map_err(|_| {
                                            RemoteEngineError::Other("CGEvent keyboard failed".into())
                                        })?;
                                    Self::tag_event(&up);
                                    up.set_string(s);
                                    up.set_flags(flags);
                                    up.post(CGEventTapLocation::HID);
                                    crate::input_pacing::pace_sleep_blocking(char_gap);
                                }
                            }
                        }
                    }
                    Ok(())
                }
                act @ ("down" | "up" | "press" | "hotkey") => {
                    let key_str = params.key.as_deref().ok_or_else(|| {
                        RemoteEngineError::InvalidArgument("keyboard key is required".into())
                    })?;
                    let trimmed_key = key_str.trim();
                    let (code, layout_flags) = if !is_modifier_key(trimmed_key)
                        && trimmed_key.chars().count() == 1
                    {
                        let ch = trimmed_key.chars().next().unwrap_or('\0');
                        if let Some((dyn_vk, dyn_flags)) =
                            crate::macos_permissions::resolve_dynamic_macos_keycode(ch)
                        {
                            (dyn_vk, CGEventFlags::from_bits_truncate(dyn_flags))
                        } else {
                            let c = macos_virtual_keycode(trimmed_key).ok_or_else(|| {
                                RemoteEngineError::InvalidArgument(format!(
                                    "unsupported key '{key_str}'"
                                ))
                            })?;
                            (c, CGEventFlags::empty())
                        }
                    } else {
                        let c = macos_virtual_keycode(trimmed_key).ok_or_else(|| {
                            RemoteEngineError::InvalidArgument(format!(
                                "unsupported key '{key_str}'"
                            ))
                        })?;
                        (c, CGEventFlags::empty())
                    };
                    if is_modifier_key(trimmed_key) {
                        let bit = Self::flag_for_modifier(trimmed_key);
                        let mut held = self.active_flags.lock();
                        if act == "down" {
                            *held |= bit;
                            Self::post_flags_changed(code, *held)?;
                        } else if act == "up" {
                            held.remove(bit);
                            Self::post_flags_changed(code, *held)?;
                        } else {
                            let with_bit = *held | bit;
                            Self::post_flags_changed(code, with_bit)?;
                            Self::post_flags_changed(code, *held)?;
                        }
                        return Ok(());
                    }

                    let explicit_flags = Self::modifier_flags(&params.modifiers);
                    let base_flags = *self.active_flags.lock();
                    let combined_flags = base_flags | explicit_flags | layout_flags;

                    // Emit FlagsChanged transitions around explicit hotkey modifiers so apps
                    // observing modifier state transitions (e.g. Spotlight / Cmd+Tab) respond reliably.
                    if matches!(act, "press" | "hotkey") && !explicit_flags.is_empty() {
                        for m in &params.modifiers {
                            if let Some(mcode) = macos_virtual_keycode(m) {
                                Self::post_flags_changed(mcode, combined_flags)?;
                            }
                        }
                    }

                    if act != "up" {
                        let down = CGEvent::new_keyboard_event(Self::source()?, code, true)
                            .map_err(|_| RemoteEngineError::Other("CGEvent key down failed".into()))?;
                        Self::tag_event(&down);
                        down.set_flags(combined_flags);
                        down.post(CGEventTapLocation::HID);
                    }
                    if act != "down" {
                        let up = CGEvent::new_keyboard_event(Self::source()?, code, false)
                            .map_err(|_| RemoteEngineError::Other("CGEvent key up failed".into()))?;
                        Self::tag_event(&up);
                        up.set_flags(combined_flags);
                        up.post(CGEventTapLocation::HID);
                    }

                    if matches!(act, "press" | "hotkey") && !explicit_flags.is_empty() {
                        for m in params.modifiers.iter().rev() {
                            if let Some(mcode) = macos_virtual_keycode(m) {
                                Self::post_flags_changed(mcode, base_flags)?;
                            }
                        }
                    }
                    Ok(())
                }
                other => Err(RemoteEngineError::InvalidArgument(format!(
                    "unsupported keyboard action '{other}'"
                ))),
            }
        }

        fn set_relative_mouse(&self, enabled: bool) -> EngineResult<()> {
            Self::ensure_ax()?;
            let connected = if enabled { 0 } else { 1 };
            let rc = unsafe { CGAssociateMouseAndMouseCursorPosition(connected) };
            if rc != 0 {
                return Err(RemoteEngineError::Other(format!(
                    "CGAssociateMouseAndMouseCursorPosition failed: {rc}"
                )));
            }
            Ok(())
        }

        fn inject_gamepad(&self, _frame: &GamepadStateFrame) -> EngineResult<()> {
            Err(RemoteEngineError::Unavailable(
                "macOS virtual HID gamepad driver is not installed on this host".to_string(),
            ))
        }

        fn release_all_modifiers(&self) -> EngineResult<()> {
            Self::ensure_ax()?;
            *self.active_flags.lock() = CGEventFlags::empty();
            for code in [0x37u16, 0x36, 0x38, 0x3C, 0x3A, 0x3D, 0x3B, 0x3E] {
                let _ = Self::post_flags_changed(code, CGEventFlags::empty());
            }
            Ok(())
        }
    }
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
mod enigo_input {
    use super::*;
    use enigo::{Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};

    pub struct EnigoInputBackend {
        enigo: Mutex<Enigo>,
    }

    impl EnigoInputBackend {
        pub fn new() -> EngineResult<Self> {
            let instance = Enigo::new(&Settings::default())
                .map_err(|e| RemoteEngineError::Unavailable(format!("enigo init failed: {e}")))?;
            Ok(Self {
                enigo: Mutex::new(instance),
            })
        }

        fn parse_button(btn: Option<&str>) -> Button {
            match btn.unwrap_or("left").to_ascii_lowercase().as_str() {
                "right" => Button::Right,
                "middle" | "center" => Button::Middle,
                _ => Button::Left,
            }
        }

        fn parse_key(raw: &str) -> Option<Key> {
            let low = raw.trim().to_ascii_lowercase();
            Some(match low.as_str() {
                "return" | "enter" | "numpadenter" => Key::Return,
                "tab" => Key::Tab,
                "space" | " " => Key::Space,
                "backspace" => Key::Backspace,
                "delete" | "forwarddelete" => Key::Delete,
                "escape" | "esc" => Key::Escape,
                "left" | "arrowleft" => Key::LeftArrow,
                "right" | "arrowright" => Key::RightArrow,
                "up" | "arrowup" => Key::UpArrow,
                "down" | "arrowdown" => Key::DownArrow,
                "home" => Key::Home,
                "end" => Key::End,
                "pageup" => Key::PageUp,
                "pagedown" => Key::PageDown,
                "capslock" => Key::CapsLock,
                "f1" => Key::F1,
                "f2" => Key::F2,
                "f3" => Key::F3,
                "f4" => Key::F4,
                "f5" => Key::F5,
                "f6" => Key::F6,
                "f7" => Key::F7,
                "f8" => Key::F8,
                "f9" => Key::F9,
                "f10" => Key::F10,
                "f11" => Key::F11,
                "f12" => Key::F12,
                "ctrl" | "control" | "controlleft" | "controlright" => Key::Control,
                "alt" | "option" | "altleft" | "altright" | "optionleft" | "optionright" => {
                    Key::Alt
                }
                "shift" | "shiftleft" | "shiftright" => Key::Shift,
                "cmd" | "command" | "meta" | "super" | "metaleft" | "metaright"
                | "commandleft" | "commandright" | "osleft" | "osright" => Key::Meta,
                "minus" => Key::Unicode('-'),
                "equal" => Key::Unicode('='),
                "bracketleft" | "leftbracket" => Key::Unicode('['),
                "bracketright" | "rightbracket" => Key::Unicode(']'),
                "backslash" => Key::Unicode('\\'),
                "semicolon" => Key::Unicode(';'),
                "quote" | "apostrophe" => Key::Unicode('\''),
                "comma" => Key::Unicode(','),
                "period" => Key::Unicode('.'),
                "slash" => Key::Unicode('/'),
                "grave" | "backquote" => Key::Unicode('`'),
                s => {
                    let mut chars = s.chars();
                    match (chars.next(), chars.next()) {
                        (Some(ch), None) => Key::Unicode(ch),
                        _ => return None,
                    }
                }
            })
        }
    }

    impl NativeInputBackend for EnigoInputBackend {
        fn execute_mouse(&self, params: &MouseActionParams) -> EngineResult<()> {
            let mut enigo = self.enigo.lock();
            let (norm_action, effective_btn) =
                normalize_mouse_action(&params.action, params.button.as_deref());
            let btn = Self::parse_button(effective_btn.as_deref());
            match norm_action.as_str() {
                "move" | "drag" => {
                    if params.relative {
                        enigo
                            .move_mouse(params.dx.unwrap_or(0), params.dy.unwrap_or(0), Coordinate::Rel)
                            .map_err(|e| RemoteEngineError::Other(e.to_string()))?;
                    } else if let (Some(x), Some(y)) = (params.x, params.y) {
                        enigo
                            .move_mouse(x, y, Coordinate::Abs)
                            .map_err(|e| RemoteEngineError::Other(e.to_string()))?;
                    }
                }
                "down" => {
                    if !params.relative {
                        if let (Some(x), Some(y)) = (params.x, params.y) {
                            enigo
                                .move_mouse(x, y, Coordinate::Abs)
                                .map_err(|e| RemoteEngineError::Other(e.to_string()))?;
                        }
                    }
                    enigo
                        .button(btn, Direction::Press)
                        .map_err(|e| RemoteEngineError::Other(e.to_string()))?;
                }
                "up" => {
                    if !params.relative {
                        if let (Some(x), Some(y)) = (params.x, params.y) {
                            enigo
                                .move_mouse(x, y, Coordinate::Abs)
                                .map_err(|e| RemoteEngineError::Other(e.to_string()))?;
                        }
                    }
                    enigo
                        .button(btn, Direction::Release)
                        .map_err(|e| RemoteEngineError::Other(e.to_string()))?;
                }
                "click" | "double_click" => {
                    let pacing = crate::input_pacing::InputPacingConfig::from_env();
                    if let (Some(x), Some(y)) = (params.x, params.y) {
                        enigo
                            .move_mouse(x, y, Coordinate::Abs)
                            .map_err(|e| RemoteEngineError::Other(e.to_string()))?;
                        crate::input_pacing::pace_sleep_blocking(pacing.mouse_primer_duration());
                    }
                    let count = if norm_action == "double_click" {
                        2
                    } else {
                        params.clicks.unwrap_or(1).clamp(1, 3)
                    };
                    for idx in 0..count {
                        enigo
                            .button(btn, Direction::Press)
                            .map_err(|e| RemoteEngineError::Other(e.to_string()))?;
                        crate::input_pacing::pace_sleep_blocking(pacing.click_gap_duration());
                        enigo
                            .button(btn, Direction::Release)
                            .map_err(|e| RemoteEngineError::Other(e.to_string()))?;
                        if idx + 1 < count {
                            crate::input_pacing::pace_sleep_blocking(
                                pacing.multi_click_gap_duration(),
                            );
                        }
                    }
                }
                "scroll" => {
                    if !params.relative {
                        if let (Some(x), Some(y)) = (params.x, params.y) {
                            enigo
                                .move_mouse(x, y, Coordinate::Abs)
                                .map_err(|e| RemoteEngineError::Other(e.to_string()))?;
                        }
                    }
                    if let Some(sy) = params.scroll_y.filter(|v| *v != 0) {
                        enigo
                            .scroll(sy, enigo::Axis::Vertical)
                            .map_err(|e| RemoteEngineError::Other(e.to_string()))?;
                    }
                    if let Some(sx) = params.scroll_x.filter(|v| *v != 0) {
                        enigo
                            .scroll(sx, enigo::Axis::Horizontal)
                            .map_err(|e| RemoteEngineError::Other(e.to_string()))?;
                    }
                }
                other => {
                    return Err(RemoteEngineError::InvalidArgument(format!(
                        "unsupported mouse action '{other}'"
                    )));
                }
            }
            Ok(())
        }

        fn execute_keyboard(&self, params: &KeyboardActionParams) -> EngineResult<()> {
            match params.action.trim().to_ascii_lowercase().as_str() {
                "release_all" => return self.release_all_modifiers(),
                "type" => {
                    let text = params.text.as_deref().unwrap_or("");
                    if crate::input_pacing::needs_clipboard_paste(text) {
                        let pacing = crate::input_pacing::InputPacingConfig::from_env();
                        let clip = crate::clipboard::ClipboardSyncEngine::new("fabushi-input");
                        let paste_attempt = crate::input_pacing::paste_text_via_clipboard_guarded(
                            &clip,
                            text,
                            pacing.clipboard_restore_duration(),
                            || {
                                let mut enigo = self.enigo.lock();
                                let _ = enigo.key(Key::Control, Direction::Press);
                                let res = enigo
                                    .key(Key::Unicode('v'), Direction::Click)
                                    .map_err(|e| RemoteEngineError::Other(e.to_string()));
                                let _ = enigo.key(Key::Control, Direction::Release);
                                res
                            },
                        );
                        if paste_attempt.is_ok() {
                            return Ok(());
                        }
                    }
                    let mut enigo = self.enigo.lock();
                    enigo
                        .text(text)
                        .map_err(|e| RemoteEngineError::Other(e.to_string()))?;
                }
                act @ ("down" | "up" | "press" | "hotkey") => {
                    let mut enigo = self.enigo.lock();
                    let key_str = params.key.as_deref().ok_or_else(|| {
                        RemoteEngineError::InvalidArgument("keyboard key required".into())
                    })?;
                    let key = Self::parse_key(key_str).ok_or_else(|| {
                        RemoteEngineError::InvalidArgument(format!("unsupported key '{key_str}'"))
                    })?;
                    let mod_keys: Vec<Key> = params
                        .modifiers
                        .iter()
                        .filter_map(|m| Self::parse_key(m))
                        .collect();
                    if matches!(act, "press" | "hotkey") {
                        for mk in &mod_keys {
                            let _ = enigo.key(*mk, Direction::Press);
                        }
                    }
                    let dir = match act {
                        "down" => Direction::Press,
                        "up" => Direction::Release,
                        _ => Direction::Click,
                    };
                    enigo
                        .key(key, dir)
                        .map_err(|e| RemoteEngineError::Other(e.to_string()))?;
                    if matches!(act, "press" | "hotkey") {
                        for mk in mod_keys.iter().rev() {
                            let _ = enigo.key(*mk, Direction::Release);
                        }
                    }
                }
                other => {
                    return Err(RemoteEngineError::InvalidArgument(format!(
                        "unsupported keyboard action '{other}'"
                    )));
                }
            }
            Ok(())
        }

        fn set_relative_mouse(&self, _enabled: bool) -> EngineResult<()> {
            Ok(())
        }

        fn inject_gamepad(&self, _frame: &GamepadStateFrame) -> EngineResult<()> {
            Err(RemoteEngineError::Unavailable(
                "virtual gamepad driver (ViGEm / uinput) is not installed on this host".to_string(),
            ))
        }

        fn release_all_modifiers(&self) -> EngineResult<()> {
            let mut enigo = self.enigo.lock();
            for key in [Key::Control, Key::Alt, Key::Shift, Key::Meta] {
                let _ = enigo.key(key, Direction::Release);
            }
            Ok(())
        }
    }
}

pub struct NativeInputEngine {
    backend: Arc<dyn NativeInputBackend>,
}

impl Default for NativeInputEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeInputEngine {
    pub fn new() -> Self {
        if is_headless_test_env() {
            return Self::with_backend(Arc::new(HeadlessInputBackend::default()));
        }
        #[cfg(target_os = "macos")]
        {
            Self::with_backend(Arc::new(macos_input::MacOsCgEventBackend::new()))
        }
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            match enigo_input::EnigoInputBackend::new() {
                Ok(b) => Self::with_backend(Arc::new(b)),
                Err(err) => {
                    tracing::warn!(error = %err, "native input driver unavailable; failing closed");
                    Self::with_backend(Arc::new(UnavailableInputBackend::new(err.to_string())))
                }
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            Self::with_backend(Arc::new(UnavailableInputBackend::new(
                "native OS input injection unavailable on this platform",
            )))
        }
    }

    pub fn with_backend(backend: Arc<dyn NativeInputBackend>) -> Self {
        Self { backend }
    }

    pub fn headless() -> Self {
        Self::with_backend(Arc::new(HeadlessInputBackend::default()))
    }

    pub fn is_available(&self) -> bool {
        self.backend.is_available()
    }

    pub fn remap_modifiers(
        modifiers: &[String],
        client_os: &str,
        host_os: &str,
        enabled: bool,
    ) -> Vec<String> {
        if !enabled || client_os.eq_ignore_ascii_case(host_os) {
            return modifiers.to_vec();
        }
        modifiers
            .iter()
            .map(|m| {
                let low = m.trim().to_ascii_lowercase();
                if host_os.eq_ignore_ascii_case("macos") && (low == "ctrl" || low == "control") {
                    "cmd".to_string()
                } else if !host_os.eq_ignore_ascii_case("macos")
                    && (low == "cmd" || low == "command" || low == "meta")
                {
                    "ctrl".to_string()
                } else {
                    m.clone()
                }
            })
            .collect()
    }

    pub fn execute_mouse_action(&self, params: &MouseActionParams) -> EngineResult<()> {
        self.backend.execute_mouse(params)
    }

    pub fn execute_keyboard_action(&self, params: &KeyboardActionParams) -> EngineResult<()> {
        self.backend.execute_keyboard(params)
    }

    pub fn set_relative_mouse(&self, enabled: bool) -> EngineResult<()> {
        self.backend.set_relative_mouse(enabled)
    }

    pub fn inject_gamepad(&self, frame: &GamepadStateFrame) -> EngineResult<()> {
        self.backend.inject_gamepad(frame)
    }

    pub fn release_all_modifiers(&self) -> EngineResult<()> {
        self.backend.release_all_modifiers()
    }

    /// Reports whether this host's native driver can deliver non-intrusive background input
    /// directly to a target window without stealing focus or warping the user's mouse cursor.
    pub fn supports_background_window_input(&self) -> bool {
        if is_headless_test_env() {
            return self.backend.is_available();
        }
        #[cfg(target_os = "macos")]
        {
            macos_bg::supports_background_window_input()
        }
        #[cfg(target_os = "windows")]
        {
            windows_bg::supports_background_window_input()
        }
        #[cfg(target_os = "linux")]
        {
            linux_bg::supports_background_window_input()
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            false
        }
    }

    /// Executes an OS-native single-window background input action (`click`, `double_click`,
    /// `right_click`, `move`, `scroll`, `drag`, `type`, `key`, `hotkey`) without stealing focus
    /// or moving the user's cursor.
    pub fn execute_window_background(
        &self,
        req: &WindowBackgroundRequest,
    ) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
        if let Some(res) = self.backend.execute_window_background(req) {
            return res;
        }
        if is_headless_test_env() {
            return execute_headless_window_background(req);
        }
        #[cfg(target_os = "macos")]
        {
            macos_bg::execute_window_background(req)
        }
        #[cfg(target_os = "windows")]
        {
            windows_bg::execute_window_background(req)
        }
        #[cfg(target_os = "linux")]
        {
            linux_bg::execute_window_background(req)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            Err(BackgroundRefusal::new(
                "background_unavailable",
                format!(
                    "native background window input is not supported on {}",
                    std::env::consts::OS
                ),
                Some("foreground"),
            ))
        }
    }

    /// Zero-sleep single-window human takeover input delivery (no primer sleeps, no blocking
    /// FocusStealGuard settle, discrete MouseDown/MouseUp/MouseMove/Dragged/Scroll/Key events).
    pub fn execute_window_background_human_fast(
        &self,
        req: &WindowHumanFastInputRequest,
    ) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
        if let Some(res) = self.backend.execute_window_background_human_fast(req) {
            return res;
        }
        if is_headless_test_env() {
            return execute_headless_window_human_fast(req);
        }
        #[cfg(target_os = "macos")]
        {
            macos_bg::execute_window_background_human_fast(req)
        }
        #[cfg(target_os = "windows")]
        {
            windows_bg::execute_window_background_human_fast(req)
        }
        #[cfg(target_os = "linux")]
        {
            linux_bg::execute_window_background_human_fast(req)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            Err(BackgroundRefusal::new(
                "background_unavailable",
                format!(
                    "native background window input is not supported on {}",
                    std::env::consts::OS
                ),
                Some("foreground"),
            ))
        }
    }
}
