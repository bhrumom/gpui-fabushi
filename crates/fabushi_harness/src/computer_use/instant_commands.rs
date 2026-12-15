//! Zero-model sub-millisecond deterministic instant command parser, voice transcript
//! noise cleaner, and 12-language whole-utterance stop-phrase detector.
//!
//! Matched requests skip the LLM planner and compile straight into canonical Fabushi
//! command lines (`scroll`, `press`, `click`, `double`, `type`, `open`), which then flow
//! through the exact same safety floor, interaction mode, and client ack path as model lines.
//! Multi-step or task-shaped phrases return `None` and route cleanly to the LLM planner.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::router::HostOs;

pub const INSTANT_REPEAT_WINDOW_MS: u64 = 15_000;
pub const INSTANT_NOTCH_PX: i32 = 120;
pub const INSTANT_DEFAULT_NOTCHES: i32 = 3;
pub const INSTANT_MAX_NOTCHES: i32 = 30;
pub const INSTANT_PAGE_FRACTION: f64 = 0.85;
pub const INSTANT_MAX_PAGES: i32 = 10;
pub const INSTANT_MAX_OPEN_CHARS: usize = 60;
pub const INSTANT_MAX_TYPE_CHARS: usize = 2_000;
pub const DEFAULT_INSTANT_FRAME_WIDTH: u32 = 1280;
pub const DEFAULT_INSTANT_FRAME_HEIGHT: u32 = 800;

/// Pointer location in frame pixels associated with a voice/UI request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstantPointer {
    pub x: i32,
    pub y: i32,
}

/// Frame dimensions in screenshot pixels used for scroll-center and page-height math.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstantFrameSize {
    pub width: u32,
    pub height: u32,
}

impl Default for InstantFrameSize {
    fn default() -> Self {
        Self { width: DEFAULT_INSTANT_FRAME_WIDTH, height: DEFAULT_INSTANT_FRAME_HEIGHT }
    }
}

/// Most recent scroll executed in the current session, enabling `"again"` / `"a little more"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastScrollState {
    pub at_ms: u64,
    pub dx: i32,
    pub dy: i32,
}

/// Mouse button for instant click commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstantClickButton {
    Left,
    Right,
    Middle,
}

/// Matched zero-model intent before frame-coordinate expansion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InstantIntentKind {
    Scroll { dx: i32, dy: i32, pages: f64 },
    RepeatScroll { dx: i32, dy: i32, scale: f64 },
    Press { keys: Vec<String> },
    Click { button: InstantClickButton, count: u8 },
    Type { text: String },
    Open { target: String },
}

/// Concrete command plan ready to pass through the safety gate and active interaction mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstantCommandPlan {
    pub kind: InstantIntentKind,
    pub command_lines: Vec<String>,
    pub requires_pointer: bool,
    pub summary: String,
}

/// Errors raised when an instant intent cannot be planned for the current frame/pointer state.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum InstantPlanError {
    #[error("no screen frame available yet to plan instant command")]
    NoFrame,
    #[error("point at the target on screen before saying click")]
    PointerRequired,
}

const TASKY_WORDS: &[&str] = &[
    "and", "then", "in", "into", "on", "onto", "to", "with", "for", "from", "at", "about",
    "after", "before", "until", "so", "that", "which", "if",
];
const LEADING_ARTICLES: &[&str] = &["a", "an", "the", "my", "some", "this", "that", "new"];
const GENERIC_OPEN_TARGETS: &[&str] = &[
    "tab", "window", "it", "this", "that", "up", "a new tab", "new tab",
];
const VALID_CANONICAL_KEYS: &[&str] = &[
    "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r",
    "s", "t", "u", "v", "w", "x", "y", "z", "0", "1", "2", "3", "4", "5", "6", "7", "8", "9",
    "=", "+", "-", "]", "[", "'", ";", "\\", ",", "/", ".", "`", "return", "tab", "space",
    "delete", "escape", "forwarddelete", "home", "end", "pageup", "pagedown", "left", "right",
    "down", "up", "help", "capslock", "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9",
    "f10", "f11", "f12", "volumeup", "volumedown", "mute", "cmd", "shift", "option", "control",
    "fn", "rightcmd", "rightshift", "rightoption", "rightcontrol",
];

/// Escapes `text` into a canonical double-quoted command string argument.
pub fn quote_command_arg(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Normalizes a key token into its canonical Fabushi key name, or `None` if unknown.
pub fn normalize_instant_key(raw: &str) -> Option<&'static str> {
    let k = raw.trim().to_ascii_lowercase();
    if k.is_empty() {
        return None;
    }
    let mapped = match k.as_str() {
        "command" | "meta" | "super" | "win" | "⌘" => "cmd",
        "rightwin" => "rightcmd",
        "alt" | "opt" | "⌥" => "option",
        "rightalt" => "rightoption",
        "ctrl" | "ctl" | "⌃" => "control",
        "rightctrl" => "rightcontrol",
        "⇧" => "shift",
        "enter" | "ret" | "↩" => "return",
        "esc" => "escape",
        "backspace" | "bksp" => "delete",
        "del" => "forwarddelete",
        "pgup" | "page_up" => "pageup",
        "pgdn" | "page_down" => "pagedown",
        "arrowleft" => "left",
        "arrowright" => "right",
        "arrowup" => "up",
        "arrowdown" => "down",
        "spacebar" => "space",
        "minus" => "-",
        "equal" | "equals" => "=",
        "comma" => ",",
        "period" => ".",
        "slash" => "/",
        "backslash" => "\\",
        "semicolon" => ";",
        "quote" => "'",
        "backtick" | "grave" => "`",
        "plus" => "+",
        other => other,
    };
    VALID_CANONICAL_KEYS.iter().copied().find(|&v| v == mapped)
}

/// Parses a `+`-separated key chord (e.g. `"cmd+shift+t"` or `"cmd++"`).
pub fn parse_key_combo(combo: &str) -> Option<Vec<String>> {
    let trimmed = combo.trim();
    if trimmed.is_empty() || trimmed == "+" {
        return None;
    }
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    let mut parts: Vec<&str> = compact.split('+').collect();
    if compact.ends_with("++") && parts.len() >= 2 && parts.last() == Some(&"") {
        parts.pop();
        if let Some(last) = parts.last_mut() {
            *last = "+";
        }
    }
    if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        out.push(normalize_instant_key(part)?.to_string());
    }
    Some(out)
}

/// Returns `true` if `text` reads like a multi-step/contextual task for the LLM planner.
pub fn is_tasky_phrase(text: &str) -> bool {
    if text.chars().any(|c| matches!(c, ',' | ';' | ':' | '!' | '?')) {
        return true;
    }
    text.split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|t| !t.is_empty())
        .any(|tok| TASKY_WORDS.contains(&tok.to_ascii_lowercase().as_str()))
}

fn starts_with_article(text: &str) -> bool {
    text.split_whitespace()
        .next()
        .is_some_and(|w| LEADING_ARTICLES.contains(&w.to_ascii_lowercase().as_str()))
}

fn strip_polite_wrappers(text: &str) -> String {
    let mut s = text.trim().replace('’', "'");
    const PREFIXES: &[&str] = &[
        "please ", "hey fabushi, ", "hey fabushi ", "fabushi, ", "fabushi ", "can you ",
        "could you ",
    ];
    loop {
        let low = s.to_ascii_lowercase();
        let matched = PREFIXES.iter().find(|&&p| low.starts_with(p)).map(|p| p.len());
        match matched {
            Some(n) => s = s[n..].trim_start().to_string(),
            None => break,
        }
    }
    let end = s.trim_end_matches(|c: char| c == '.' || c == '!' || c.is_whitespace());
    let low_end = end.to_ascii_lowercase();
    let base = if low_end.ends_with(", please") {
        end[..end.len() - 8].trim_end()
    } else if low_end.ends_with(" please") {
        end[..end.len() - 7].trim_end()
    } else {
        end
    };
    base.trim_end_matches(|c: char| c == '.' || c == '!' || c.is_whitespace())
        .trim()
        .to_string()
}

fn unquote_exact(s: &str) -> Option<&str> {
    let t = s.trim();
    if t.len() < 2 {
        return None;
    }
    if (t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')) {
        return Some(&t[1..t.len() - 1]);
    }
    if t.starts_with('“') && t.ends_with('”') {
        let start = '“'.len_utf8();
        let end = t.len() - '”'.len_utf8();
        if start <= end {
            return Some(&t[start..end]);
        }
    }
    None
}

fn parse_small_count_word(word: &str) -> Option<i32> {
    match word {
        "a" | "one" | "1" => Some(1),
        "two" | "2" => Some(2),
        "three" | "3" => Some(3),
        "four" | "4" => Some(4),
        "five" | "5" => Some(5),
        other => other.parse::<i32>().ok(),
    }
}

fn valid_open_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= INSTANT_MAX_OPEN_CHARS
        && name.split_whitespace().count() <= 4
        && name.chars().all(|c| {
            c.is_alphanumeric() || matches!(c, ' ' | '.' | '\'' | '&' | '+' | '~' | '/' | '-' | '_')
        })
        && !starts_with_article(name)
        && !is_tasky_phrase(name)
        && !GENERIC_OPEN_TARGETS.contains(&name.to_ascii_lowercase().as_str())
}

fn recent_scroll(last_scroll: Option<LastScrollState>, now_ms: u64) -> Option<(i32, i32)> {
    let last = last_scroll?;
    if now_ms >= last.at_ms
        && now_ms - last.at_ms <= INSTANT_REPEAT_WINDOW_MS
        && (last.dx != 0 || last.dy != 0)
    {
        Some((last.dx, last.dy))
    } else {
        None
    }
}

fn match_scroll(words: &[&str]) -> Option<InstantIntentKind> {
    if words.len() == 2 && words[0] == "page" && matches!(words[1], "up" | "down") {
        let pages = if words[1] == "down" { 1.0 } else { -1.0 };
        return Some(InstantIntentKind::Scroll { dx: 0, dy: 0, pages });
    }
    if matches!(words.first(), Some(&"scroll" | &"go" | &"move"))
        && words.len() >= 3
        && matches!(words[1], "up" | "down")
    {
        let sign = if words[1] == "down" { 1 } else { -1 };
        let mut tail = &words[2..];
        if tail.first() == Some(&"by") {
            tail = &tail[1..];
        }
        if let Some(&unit) = tail.last() {
            if matches!(unit, "page" | "pages" | "screen" | "screens") {
                let qty = &tail[..tail.len() - 1];
                if qty == ["half"] || qty == ["half", "a"] || qty == ["half", "of", "a"] {
                    return Some(InstantIntentKind::Scroll { dx: 0, dy: 0, pages: sign as f64 * 0.5 });
                }
                if qty.len() == 1 || (qty.len() == 2 && matches!(qty[1], "full" | "whole" | "entire")) {
                    let count = parse_small_count_word(qty[0])?;
                    if (1..=INSTANT_MAX_PAGES).contains(&count) {
                        return Some(InstantIntentKind::Scroll { dx: 0, dy: 0, pages: (sign * count) as f64 });
                    }
                }
                return None;
            }
        }
    }
    if words.first() == Some(&"scroll") && words.len() >= 2 && matches!(words[1], "up" | "down") {
        let sign = if words[1] == "down" { 1 } else { -1 };
        let mut tail = &words[2..];
        if tail.first() == Some(&"by") {
            tail = &tail[1..];
        }
        let notches = if tail.is_empty() || tail == ["more"] {
            INSTANT_DEFAULT_NOTCHES
        } else if tail == ["a", "little", "bit"] || tail == ["a", "bit"] || tail == ["a", "little"] {
            1
        } else if tail == ["a", "lot"] {
            8
        } else if (tail.len() == 1
            || (tail.len() == 2 && matches!(tail[1], "times" | "notches" | "steps" | "lines")))
            && tail[0].chars().all(|c| c.is_ascii_digit())
        {
            let n = tail[0].parse::<i32>().ok()?;
            if !(1..=INSTANT_MAX_NOTCHES).contains(&n) {
                return None;
            }
            n
        } else {
            return None;
        };
        return Some(InstantIntentKind::Scroll { dx: 0, dy: sign * notches * INSTANT_NOTCH_PX, pages: 0.0 });
    }
    None
}

fn match_another_or_repeat(
    words: &[&str],
    last_scroll: Option<LastScrollState>,
    now_ms: u64,
) -> Option<InstantIntentKind> {
    let joined = words.join(" ");
    let is_another_page = matches!(
        joined.as_str(),
        "another page" | "another full page" | "another screen" | "another full screen"
            | "one more page" | "one more full page" | "one more screen" | "one more full screen"
            | "next page" | "next full page" | "next screen" | "next full screen"
    );
    let is_bare_another = matches!(joined.as_str(), "another" | "another one");
    if is_another_page || is_bare_another {
        if let Some((dx, dy)) = recent_scroll(last_scroll, now_ms) {
            return Some(InstantIntentKind::RepeatScroll { dx, dy, scale: 1.0 });
        }
        return if is_bare_another {
            None
        } else {
            Some(InstantIntentKind::Scroll { dx: 0, dy: 0, pages: 1.0 })
        };
    }
    let is_full = matches!(
        joined.as_str(),
        "again" | "once more" | "one more time" | "keep going" | "keep scrolling" | "scroll more" | "more"
    );
    let is_half = matches!(
        joined.as_str(),
        "a little more" | "little more" | "a little bit more" | "little bit more"
            | "a bit more" | "bit more" | "a tiny bit more" | "tiny bit more"
            | "a tiny more" | "tiny more" | "a wee bit more" | "wee bit more"
    );
    if is_full || is_half {
        if let Some((dx, dy)) = recent_scroll(last_scroll, now_ms) {
            return Some(InstantIntentKind::RepeatScroll { dx, dy, scale: if is_half { 0.5 } else { 1.0 } });
        }
    }
    None
}

/// Matches `text` against Fabushi's zero-model deterministic English instant grammar.
pub fn parse_instant_intent(
    text: &str,
    os: &HostOs,
    now_ms: u64,
    last_scroll: Option<LastScrollState>,
) -> Option<InstantIntentKind> {
    if text.trim().contains('\n') || text.len() > INSTANT_MAX_TYPE_CHARS + 16 {
        return None;
    }
    let cleaned = strip_polite_wrappers(text);
    if cleaned.is_empty() {
        return None;
    }
    let (verb_raw, rest_raw) = match cleaned.split_once(char::is_whitespace) {
        Some((v, r)) => (v, r.trim()),
        None => (cleaned.as_str(), ""),
    };
    let verb = verb_raw.to_ascii_lowercase();

    if verb == "type" && !rest_raw.is_empty() {
        let body = if let Some(q) = unquote_exact(rest_raw) {
            q
        } else {
            if starts_with_article(rest_raw) || is_tasky_phrase(rest_raw) {
                return None;
            }
            rest_raw
        };
        if body.is_empty()
            || body.chars().count() > INSTANT_MAX_TYPE_CHARS
            || body.contains('\n')
            || body.chars().any(char::is_control)
        {
            return None;
        }
        return Some(InstantIntentKind::Type { text: body.to_string() });
    }

    if verb == "open" && !rest_raw.is_empty() {
        let mut name = rest_raw.to_string();
        let low_n = name.to_ascii_lowercase();
        if low_n.starts_with("the ") {
            name = name[4..].trim().to_string();
        } else if low_n.starts_with("my ") {
            name = name[3..].trim().to_string();
        }
        let low_n = name.to_ascii_lowercase();
        for suffix in [" application", " app", " folder"] {
            if low_n.ends_with(suffix) {
                name = name[..name.len() - suffix.len()].trim().to_string();
                break;
            }
        }
        return valid_open_name(&name).then_some(InstantIntentKind::Open { target: name });
    }

    let low = cleaned.to_ascii_lowercase();
    let words: Vec<&str> = low.split_whitespace().collect();
    if let Some(scroll) = match_scroll(&words) {
        return Some(scroll);
    }
    if let Some(rep) = match_another_or_repeat(&words, last_scroll, now_ms) {
        return Some(rep);
    }

    // Tab navigation: `[go|switch to] [the] next|previous|prev tab`
    let mut tab_w = words.as_slice();
    if tab_w.len() >= 2 && matches!(tab_w[0], "go" | "switch") && tab_w[1] == "to" {
        tab_w = &tab_w[2..];
    }
    if tab_w.first() == Some(&"the") {
        tab_w = &tab_w[1..];
    }
    if tab_w.len() == 2 && tab_w[1] == "tab" && matches!(tab_w[0], "next" | "previous" | "prev") {
        let keys = if tab_w[0] == "next" {
            vec!["control".into(), "tab".into()]
        } else {
            vec!["control".into(), "shift".into(), "tab".into()]
        };
        return Some(InstantIntentKind::Press { keys });
    }

    // Zoom: OS-aware `cmd` on macOS, `control` on Windows/Linux.
    if words.len() == 2 && words[0] == "zoom" && matches!(words[1], "in" | "out") {
        let modifier = if *os == HostOs::MacOs { "cmd" } else { "control" };
        let key = if words[1] == "in" { "=" } else { "-" };
        return Some(InstantIntentKind::Press { keys: vec![modifier.into(), key.into()] });
    }

    // Key chord: `press [the] <chord> [key|keys]`
    if verb == "press" && !rest_raw.is_empty() {
        let mut chord = rest_raw.to_string();
        if chord.to_ascii_lowercase().starts_with("the ") {
            chord = chord[4..].trim().to_string();
        }
        let low_c = chord.to_ascii_lowercase();
        for suffix in [" keys", " key"] {
            if low_c.ends_with(suffix) {
                chord = chord[..chord.len() - suffix.len()].trim().to_string();
                break;
            }
        }
        let tokens: Vec<&str> = chord
            .split(|c: char| c == '+' || c.is_whitespace())
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.is_empty() || tokens.len() > 5 {
            return None;
        }
        return Some(InstantIntentKind::Press { keys: parse_key_combo(&tokens.join("+"))? });
    }

    // Clicks at cursor: `click | double click | right click [here|there|it|that]`
    let mut click_w = words.as_slice();
    if let Some(&last) = click_w.last() {
        if matches!(last, "here" | "there" | "it" | "that") {
            click_w = &click_w[..click_w.len() - 1];
        }
    }
    match click_w.join(" ").as_str() {
        "click" => Some(InstantIntentKind::Click { button: InstantClickButton::Left, count: 1 }),
        "double click" | "double-click" | "doubleclick" => {
            Some(InstantIntentKind::Click { button: InstantClickButton::Left, count: 2 })
        }
        "right click" | "right-click" | "rightclick" => {
            Some(InstantIntentKind::Click { button: InstantClickButton::Right, count: 1 })
        }
        _ => None,
    }
}

fn scaled_scroll_delta(value: i32, factor: f64) -> i32 {
    if value == 0 {
        return 0;
    }
    let mag = ((value.abs() as f64) * factor).round().max(40.0) as i32;
    if value < 0 { -mag } else { mag }
}

/// Converts a matched [`InstantIntentKind`] into concrete Fabushi command lines for `frame`.
pub fn plan_instant_command(
    intent: InstantIntentKind,
    frame: InstantFrameSize,
    pointer: Option<InstantPointer>,
) -> Result<InstantCommandPlan, InstantPlanError> {
    if frame.width == 0 || frame.height == 0 {
        return Err(InstantPlanError::NoFrame);
    }
    let bounded_pointer = pointer.filter(|p| {
        p.x >= 0 && p.y >= 0 && (p.x as u32) < frame.width && (p.y as u32) < frame.height
    });
    let (x, y) = bounded_pointer
        .map(|p| (p.x, p.y))
        .unwrap_or(((frame.width / 2) as i32, (frame.height / 2) as i32));

    let (line, requires_pointer) = match &intent {
        InstantIntentKind::Scroll { dx, dy, pages } => {
            let eff_dy = if *pages != 0.0 {
                let raw = (pages.abs() * (frame.height as f64) * INSTANT_PAGE_FRACTION)
                    .round()
                    .max(INSTANT_NOTCH_PX as f64) as i32;
                if *pages < 0.0 { -raw } else { raw }
            } else {
                *dy
            };
            (format!("scroll {x} {y} {dx} {eff_dy}"), false)
        }
        InstantIntentKind::RepeatScroll { dx, dy, scale } => (
            format!("scroll {x} {y} {} {}", scaled_scroll_delta(*dx, *scale), scaled_scroll_delta(*dy, *scale)),
            false,
        ),
        InstantIntentKind::Press { keys } => (format!("press {}", keys.join("+")), false),
        InstantIntentKind::Type { text } => (format!("type {}", quote_command_arg(text)), false),
        InstantIntentKind::Open { target } => (format!("open {}", quote_command_arg(target)), false),
        InstantIntentKind::Click { button, count } => {
            let p = bounded_pointer.ok_or(InstantPlanError::PointerRequired)?;
            let cmd = if *count == 2 {
                format!("double {} {}", p.x, p.y)
            } else {
                match button {
                    InstantClickButton::Left => format!("click {} {}", p.x, p.y),
                    InstantClickButton::Right => format!("click {} {} right", p.x, p.y),
                    InstantClickButton::Middle => format!("click {} {} middle", p.x, p.y),
                }
            };
            (cmd, true)
        }
    };

    Ok(InstantCommandPlan {
        kind: intent,
        summary: line.clone(),
        command_lines: vec![line],
        requires_pointer,
    })
}

/// Top-level zero-model instant command matcher using default `1280×800` reference dimensions.
pub fn parse_instant_command(
    text: &str,
    os: &HostOs,
    pointer: Option<InstantPointer>,
    now_ms: u64,
    last_scroll: Option<LastScrollState>,
) -> Option<InstantCommandPlan> {
    let intent = parse_instant_intent(text, os, now_ms, last_scroll)?;
    match plan_instant_command(intent.clone(), InstantFrameSize::default(), pointer) {
        Ok(plan) => Some(plan),
        Err(InstantPlanError::PointerRequired) => Some(InstantCommandPlan {
            kind: intent,
            command_lines: Vec::new(),
            requires_pointer: true,
            summary: "click requires active pointer over captured screen".into(),
        }),
        Err(InstantPlanError::NoFrame) => None,
    }
}

/// Removes non-speech STT annotations (`[BLANK_AUDIO]`, `(coughing)`, `*laughs*`, `♪`, `♫`)
/// and returns `""` when no spoken letters or digits remain.
pub fn clean_voice_transcript(text: &str) -> String {
    let mut stripped = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        let close = match ch {
            '[' => Some(']'),
            '(' => Some(')'),
            '*' => Some('*'),
            '♪' | '♫' => {
                stripped.push(' ');
                continue;
            }
            other => {
                stripped.push(other);
                continue;
            }
        };
        if let Some(end_ch) = close {
            for next in chars.by_ref() {
                if next == end_ch {
                    break;
                }
            }
            stripped.push(' ');
        }
    }
    if !stripped.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_stop_utterance(text: &str) -> String {
    let cleaned = clean_voice_transcript(text).replace('’', "'").to_lowercase();
    let mut out = String::with_capacity(cleaned.len());
    for ch in cleaned.chars() {
        if ('\u{0300}'..='\u{036F}').contains(&ch) || ('\u{064B}'..='\u{065F}').contains(&ch) {
            continue;
        }
        let fold = match ch {
            'ê' | 'é' | 'è' | 'ë' => 'e',
            'à' | 'â' | 'ä' => 'a',
            'ö' | 'ô' => 'o',
            'ü' | 'û' | 'ù' => 'u',
            'ç' => 'c',
            'أ' | 'إ' | 'آ' => 'ا',
            c if c.is_alphanumeric() || c == '\'' || c == '-' => c,
            _ => ' ',
        };
        out.push(fold);
    }
    out.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| matches!(c, ' ' | '\'' | '-'))
        .to_string()
}

/// Whole-utterance stop phrases across 12 languages: EN, ZH, JA, KO, ES, FR, DE, PT, RU, AR, HI, IT.
const STOP_PHRASES_12_LANG: &[&str] = &[
    "stop", "stop it", "stop now", "stop that", "stop stop", "cancel", "cancel that", "cancel it",
    "abort", "halt", "never mind", "nevermind", "freeze",
    "停", "停止", "停下", "别动", "取消", "算了",
    "止めて", "やめて", "ストップ", "止まれ", "キャンセル",
    "멈춰", "그만", "정지", "취소",
    "para", "pare", "detente", "alto", "cancela", "basta",
    "arrete", "arretez", "arrete-toi", "arrete toi", "arrete ca", "stoppe", "annule", "annuler",
    "stopp", "abbrechen", "aufhoren", "aufhoeren", "hor auf", "hoer auf",
    "parar", "cancelar", "chega",
    "стоп", "остановись", "хватит", "отмена",
    "توقف", "وقف", "قف", "اوقف", "كفى", "الغاء", "الغ",
    "रुको", "बंद करो", "रुक जाओ",
    "ferma", "fermati", "annulla", "interrompi",
];

const STOP_POLITE_TOKENS: &[&str] = &[
    "hey", "ok", "okay", "please", "fabushi", "s'il te plait", "por favor", "bitte",
    "per favore", "من فضلك",
];

/// Returns `true` when the ENTIRE utterance is a stop command in any of 12 languages.
/// Partial tasks like `"stop the timer"` return `false`.
pub fn is_stop_phrase(text: &str) -> bool {
    let mut s = normalize_stop_utterance(text);
    if s.is_empty() {
        return false;
    }
    loop {
        let mut changed = false;
        for &polite in STOP_POLITE_TOKENS {
            let lead = format!("{polite} ");
            if let Some(rest) = s.strip_prefix(&lead) {
                s = rest.trim().to_string();
                changed = true;
            }
            let trail = format!(" {polite}");
            if let Some(rest) = s.strip_suffix(&trail) {
                s = rest.trim().to_string();
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    if STOP_PHRASES_12_LANG.contains(&s.as_str()) {
        return true;
    }
    let parts: Vec<&str> = s.split_whitespace().collect();
    matches!(parts.len(), 2 | 3)
        && parts.iter().all(|&p| p == parts[0])
        && STOP_PHRASES_12_LANG.contains(&parts[0])
}
