//! Keys and IME composition/commit events from the app as CEF browser host calls.

use cef::{BrowserHost, CefString, ImplBrowserHost, KeyEvent, KeyEventType, Range, sys};

use crate::handlers::{
    ascii_vk, event_flag, mac_key_code, named_codes, named_control_codes, native_key_code,
};

/// Returns CEF's sentinel invalid range (`CefRange::InvalidRange()` / `gfx::Range::InvalidRange()`).
///
/// CEF's C-to-C++ wrapper (`browser_host_cpptoc.cc`) enforces non-NULL pointers for `const CefRange&`
/// parameters (`replacement_range` and `selection_range`) on `ime_commit_text` and
/// `ime_set_composition`: passing `None` (`NULL`) triggers an immediate silent early `return;` before
/// reaching Chromium/Blink. Passing `Some(&cef_invalid_range())` instructs Blink to replace the
/// active composition or insert at the current caret.
pub(crate) fn cef_invalid_range() -> Range {
    Range { from: u32::MAX, to: u32::MAX }
}

/// Computes the UTF-16 selection range inside an IME composition string for `ime_set_composition`.
///
/// When `selection` is omitted, places the collapsed caret at the end of `preedit` in UTF-16 code
/// units; otherwise clamps both endpoints to `0..=utf16_len`.
pub(crate) fn ime_composition_selection_range(
    preedit: &str,
    selection: Option<(u32, u32)>,
) -> Range {
    let utf16_len = preedit.encode_utf16().count().min(u32::MAX as usize) as u32;
    match selection {
        Some((start, end)) => Range { from: start.min(utf16_len), to: end.min(utf16_len) },
        None => Range { from: utf16_len, to: utf16_len },
    }
}

/// Commits IME text (or host-pasted plain text) into the focused Blink widget with a valid non-NULL
/// `CefRange::InvalidRange()` replacement range and `relative_cursor_pos = 0` (caret after text).
pub(crate) fn send_ime_commit(host: &BrowserHost, text: &str) {
    let replacement = cef_invalid_range();
    host.ime_commit_text(Some(&CefString::from(text)), Some(&replacement), 0);
}

/// Updates or cancels the active IME preedit composition in Blink with valid non-NULL
/// `replacement_range` (`InvalidRange`) and UTF-16 `selection_range`.
pub(crate) fn send_ime_composition(
    host: &BrowserHost,
    preedit: &str,
    selection: Option<(u32, u32)>,
) {
    if preedit.is_empty() {
        host.ime_cancel_composition();
        return;
    }
    let replacement = cef_invalid_range();
    let selection_range = ime_composition_selection_range(preedit, selection);
    // `underlines = None` is explicitly optional in `cef_browser.h`; Blink automatically applies a
    // theme-aware composition underline (`Color::kTransparent`) that remains legible on both light
    // and dark pages.
    host.ime_set_composition(
        Some(&CefString::from(preedit)),
        None,
        Some(&replacement),
        Some(&selection_range),
    );
}

fn suppresses_char_event(modifiers: u32) -> bool {
    let shortcut_mask = event_flag(sys::cef_event_flags_t::EVENTFLAG_CONTROL_DOWN)
        | event_flag(sys::cef_event_flags_t::EVENTFLAG_COMMAND_DOWN);
    (modifiers & shortcut_mask) != 0
}

fn push_named_key_events(
    out: &mut Vec<KeyEvent>,
    down: bool,
    vk: i32,
    mac: i32,
    ch: Option<u16>,
    modifiers: u32,
) {
    let mc = native_key_code(vk, mac);
    let ty = if down {
        sys::cef_key_event_type_t::KEYEVENT_RAWKEYDOWN
    } else {
        sys::cef_key_event_type_t::KEYEVENT_KEYUP
    };
    out.push(KeyEvent {
        type_: KeyEventType::from(ty),
        modifiers,
        windows_key_code: vk,
        native_key_code: mc,
        character: ch.unwrap_or(0),
        unmodified_character: ch.unwrap_or(0),
        ..Default::default()
    });
    if down && !suppresses_char_event(modifiers) && let Some(c) = ch {
        let char_vk = if cfg!(windows) { i32::from(c) } else { vk };
        out.push(KeyEvent {
            type_: KeyEventType::from(sys::cef_key_event_type_t::KEYEVENT_CHAR),
            modifiers,
            windows_key_code: char_vk,
            native_key_code: mc,
            character: c,
            unmodified_character: c,
            ..Default::default()
        });
    }
}

/// Builds the exact CEF `KeyEvent` sequence for one host key message.
///
/// Order of resolution:
/// 1. Non-printable / control named keys (`Enter`/`Return`/`Tab`/`Escape`/arrows/`F1..F12`) take
///    precedence over `text` so `Enter` carrying `text: Some("\r")` always uses `vk=0x0D` /
///    `mac=36` instead of `ascii_vk('\r') == 0`.
/// 2. Text payloads (`Some(s)` with `!s.is_empty()`), mapping embedded `\r`/`\n`/`\t` to their
///    canonical control keycodes and skipping `KEYEVENT_CHAR` when Control/Command is held.
/// 3. Remaining `named` keys (including `"Space"`, `" "`, and single ASCII chars for `KeyUp`).
pub(crate) fn build_key_events(
    down: bool,
    text: Option<&str>,
    named: Option<&str>,
    modifiers: u32,
) -> Vec<KeyEvent> {
    let mut out = Vec::with_capacity(2);
    if let Some(name) = named
        && let Some((vk, mac, ch)) = named_control_codes(name)
    {
        push_named_key_events(&mut out, down, vk, mac, ch, modifiers);
        return out;
    }
    if let Some(s) = text.filter(|s| !s.is_empty()) {
        if matches!(s, "\r" | "\n" | "\r\n") {
            push_named_key_events(&mut out, down, 0x0D, 36, Some('\r' as u16), modifiers);
            return out;
        }
        if s == "\t" {
            push_named_key_events(&mut out, down, 0x09, 48, None, modifiers);
            return out;
        }
        let suppress_char = suppresses_char_event(modifiers);
        for ch in s.chars() {
            if matches!(ch, '\r' | '\n') {
                push_named_key_events(&mut out, down, 0x0D, 36, Some('\r' as u16), modifiers);
                continue;
            }
            if ch == '\t' {
                push_named_key_events(&mut out, down, 0x09, 48, None, modifiers);
                continue;
            }
            let vk = ascii_vk(ch);
            let mc = native_key_code(vk, mac_key_code(ch));
            let mut utf16 = [0u16; 2];
            let units: &[u16] = ch.encode_utf16(&mut utf16);
            let mut unmod_utf16 = [0u16; 2];
            let unmod = ch.to_ascii_lowercase().encode_utf16(&mut unmod_utf16)[0];
            if down {
                out.push(KeyEvent {
                    type_: KeyEventType::from(sys::cef_key_event_type_t::KEYEVENT_RAWKEYDOWN),
                    modifiers,
                    windows_key_code: vk,
                    native_key_code: mc,
                    character: units[0],
                    unmodified_character: unmod,
                    ..Default::default()
                });
                if !suppress_char {
                    for &unit in units {
                        // Windows CEF reads the UTF-16 character from `windows_key_code` (as in
                        // `WM_CHAR`), whereas Linux CEF maps `windows_key_code` through
                        // `XKeysymForWindowsKeyCode` and reads the character from `character`.
                        let char_vk = if cfg!(windows) { i32::from(unit) } else { vk };
                        out.push(KeyEvent {
                            type_: KeyEventType::from(sys::cef_key_event_type_t::KEYEVENT_CHAR),
                            modifiers,
                            windows_key_code: char_vk,
                            native_key_code: mc,
                            character: unit,
                            unmodified_character: if units.len() == 1 { unmod } else { unit },
                            ..Default::default()
                        });
                    }
                }
            } else {
                out.push(KeyEvent {
                    type_: KeyEventType::from(sys::cef_key_event_type_t::KEYEVENT_KEYUP),
                    modifiers,
                    windows_key_code: vk,
                    native_key_code: mc,
                    character: units[0],
                    unmodified_character: unmod,
                    ..Default::default()
                });
            }
        }
        return out;
    }
    if let Some(name) = named
        && let Some((vk, mac, ch)) = named_codes(name)
    {
        push_named_key_events(&mut out, down, vk, mac, ch, modifiers);
    }
    out
}

pub fn send_key(
    host: &BrowserHost,
    down: bool,
    text: Option<&str>,
    named: Option<&str>,
    modifiers: u32,
) {
    for ev in build_key_events(down, text, named, modifiers) {
        host.send_key_event(Some(&ev));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::{MAC_KEY_CODE_UNKNOWN, mac_key_code};

    #[test]
    fn enter_with_carriage_return_text_preserves_vk_13_and_native_code() {
        let events = build_key_events(true, Some("\r"), Some("Enter"), 0);
        assert_eq!(events.len(), 2, "Enter down must emit RAWKEYDOWN + CHAR");
        assert_eq!(
            *events[0].type_.as_ref(),
            sys::cef_key_event_type_t::KEYEVENT_RAWKEYDOWN
        );
        assert_eq!(events[0].windows_key_code, 0x0D);
        assert_eq!(events[0].native_key_code, native_key_code(0x0D, 36));
        assert_eq!(events[0].character, '\r' as u16);

        assert_eq!(
            *events[1].type_.as_ref(),
            sys::cef_key_event_type_t::KEYEVENT_CHAR
        );
        assert_eq!(events[1].windows_key_code, 0x0D);
        assert_eq!(events[1].character, '\r' as u16);

        // Aliases & control text alone also resolve to canonical Enter.
        for (txt, nm) in [
            (None, Some("Return")),
            (None, Some("enter")),
            (None, Some("NumpadEnter")),
            (Some("\n"), None),
            (Some("\r"), None),
        ] {
            let evs = build_key_events(true, txt, nm, 0);
            assert_eq!(evs.len(), 2, "expected RAWKEYDOWN+CHAR for ({txt:?}, {nm:?})");
            assert_eq!(evs[0].windows_key_code, 0x0D);
            assert_eq!(evs[0].native_key_code, native_key_code(0x0D, 36));
        }
    }

    #[test]
    fn printable_key_up_via_named_is_not_dropped_and_aliases_work() {
        let up = build_key_events(false, None, Some("a"), 0);
        assert_eq!(up.len(), 1);
        assert_eq!(
            *up[0].type_.as_ref(),
            sys::cef_key_event_type_t::KEYEVENT_KEYUP
        );
        assert_eq!(up[0].windows_key_code, 'A' as i32);

        let esc = build_key_events(true, None, Some("esc"), 0);
        assert_eq!(esc.len(), 1);
        assert_eq!(esc[0].windows_key_code, 0x1B);

        let space = build_key_events(true, None, Some("Space"), 0);
        assert_eq!(space.len(), 2);
        assert_eq!(space[0].windows_key_code, 0x20);
        assert_eq!(space[1].character, ' ' as u16);

        let ins = build_key_events(true, None, Some("Insert"), 0);
        assert_eq!(ins.len(), 1);
        assert_eq!(ins[0].windows_key_code, 0x2D);
    }

    #[test]
    fn control_and_command_chords_suppress_char_event() {
        let ctrl = event_flag(sys::cef_event_flags_t::EVENTFLAG_CONTROL_DOWN);
        let cmd = event_flag(sys::cef_event_flags_t::EVENTFLAG_COMMAND_DOWN);

        let ctrl_a = build_key_events(true, Some("a"), None, ctrl);
        assert_eq!(ctrl_a.len(), 1, "Ctrl+a must not emit KEYEVENT_CHAR");
        assert_eq!(
            *ctrl_a[0].type_.as_ref(),
            sys::cef_key_event_type_t::KEYEVENT_RAWKEYDOWN
        );

        let cmd_enter = build_key_events(true, Some("\r"), Some("Enter"), cmd);
        assert_eq!(cmd_enter.len(), 1, "Cmd+Enter must not emit KEYEVENT_CHAR");
        assert_eq!(cmd_enter[0].windows_key_code, 0x0D);
    }

    #[test]
    fn unknown_and_non_ascii_chars_do_not_map_to_macos_key_a() {
        assert_eq!(mac_key_code('a'), 0);
        assert_eq!(mac_key_code('\r'), MAC_KEY_CODE_UNKNOWN);
        assert_eq!(mac_key_code('中'), MAC_KEY_CODE_UNKNOWN);
        assert_ne!(mac_key_code('中'), 0, "unknown char must never alias kVK_ANSI_A");
    }

    #[test]
    fn literal_text_words_are_not_misinterpreted_as_named_control_keys() {
        let evs = build_key_events(true, Some("end"), None, 0);
        assert_eq!(evs.len(), 6, "typing 'end' must emit RAWKEYDOWN+CHAR for each letter");
        assert_eq!(evs[0].windows_key_code, 'E' as i32);
        assert_eq!(evs[2].windows_key_code, 'N' as i32);
        assert_eq!(evs[4].windows_key_code, 'D' as i32);
    }

    #[test]
    fn cef_ime_invalid_range_matches_chromium_sentinel() {
        let r = cef_invalid_range();
        assert_eq!(r.from, u32::MAX);
        assert_eq!(r.to, u32::MAX);
    }

    #[test]
    fn ime_composition_selection_range_tracks_utf16_length_and_clamps_explicit_selection() {
        let pinyin = ime_composition_selection_range("ni'hao", None);
        assert_eq!((pinyin.from, pinyin.to), (6, 6));

        let cjk = ime_composition_selection_range("你好世界", None);
        assert_eq!((cjk.from, cjk.to), (4, 4));

        // Surrogate-pair emoji takes 2 UTF-16 code units.
        let emoji = ime_composition_selection_range("你😀好", None);
        assert_eq!((emoji.from, emoji.to), (4, 4));

        // Mid-preedit caret and range selection preserve exact UTF-16 offsets and clamp overflow.
        let mid = ime_composition_selection_range("nihao", Some((2, 2)));
        assert_eq!((mid.from, mid.to), (2, 2));

        let clamped = ime_composition_selection_range("你好", Some((1, 99)));
        assert_eq!((clamped.from, clamped.to), (1, 2));
    }
}
