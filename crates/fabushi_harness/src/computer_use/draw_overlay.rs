//! 16-verb overlay drawing & written answer-card grammar, anti-phishing / anti-spoofing
//! guardrails, [`DrawBoard`] lifecycle management, and [`DrawBudget`] rate-limiting for Fabushi
//! Guide and active CUA annotation modes.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const BRAND_HEADER: &str = "Fabushi";
pub const BRAND_MARK: &str = "F";
pub const DRAW_VISIBLE_PROMPT_NOTE: &str = "Fabushi's own screen annotations (marked with the F badge or Fabushi header) appear in screenshots so you can verify placement; never click or treat Fabushi's own annotations as app UI.";

pub const DRAW_MAX_LABEL_CHARS: usize = 120;
pub const DRAW_MAX_TEXT_CHARS: usize = 120;
pub const DRAW_MAX_CARD_CHARS: usize = 600;
pub const DRAW_MAX_ANSWER_CHARS: usize = 4_000;
pub const DRAW_MAX_STROKE_POINTS: usize = 48;
pub const DRAW_MAX_INK_MOVES: usize = 64;
pub const DRAW_MAX_STEP_NUMBER: u32 = 99;
pub const DRAW_MAX_WIDTH_PX: u32 = 24;
pub const DRAW_MIN_SPEED: u32 = 50;
pub const DRAW_MAX_SPEED: u32 = 4_000;
pub const DRAW_MAX_ELEMENT_ID: u32 = 100_000;
pub const DRAW_MIN_ALPHA: u8 = 0x40;
pub const DRAW_MAX_ON_SCREEN: usize = 24;
pub const DRAW_MAX_KEPT: usize = 8;
pub const DRAW_MAX_PER_TURN: usize = 12;
pub const DRAW_MAX_PER_10S: usize = 24;
pub const DRAW_ROLLING_WINDOW_MS: u64 = 10_000;
pub const DRAW_MAX_ANSWERS_PER_TURN: usize = 2;
pub const DRAW_DEFAULT_LIFE_MS: u64 = 6_000;
pub const DRAW_FADE_IN_MS: u64 = 150;
pub const DRAW_FADE_OUT_MS: u64 = 800;
pub const REFUSED_DRAW_ICONS: [&str; 2] = ["apple.logo", "applelogo"];

const NAMED_COLORS: [(&str, u32); 15] = [
    ("red", 0xFF3B30), ("orange", 0xFF9500), ("yellow", 0xFFCC00), ("green", 0x34C759),
    ("mint", 0x00C7BE), ("teal", 0x30B0C7), ("cyan", 0x32ADE6), ("blue", 0x007AFF),
    ("indigo", 0x5856D6), ("purple", 0xAF52DE), ("pink", 0xFF2D55), ("brown", 0xA2845E),
    ("gray", 0x8E8E93), ("white", 0xFFFFFF), ("black", 0x000000),
];

/// All 16 verbs of Fabushi's overlay drawing and answer-card grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrawVerb {
    Box, Highlight, Circle, Ellipse, Line, Arrow, Stroke, Pen,
    Marker, Step, Label, Card, Text, Erase, Clear, Answer,
}

impl DrawVerb {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Box => "box", Self::Highlight => "highlight", Self::Circle => "circle",
            Self::Ellipse => "ellipse", Self::Line => "line", Self::Arrow => "arrow",
            Self::Stroke => "stroke", Self::Pen => "pen", Self::Marker => "marker",
            Self::Step => "step", Self::Label => "label", Self::Card => "card",
            Self::Text => "text", Self::Erase => "erase", Self::Clear => "clear", Self::Answer => "answer",
        }
    }

    pub fn from_verb_or_alias(word: &str) -> Option<Self> {
        match word.trim().to_ascii_lowercase().as_str() {
            "box" | "rect" | "rectangle" => Some(Self::Box), "highlight" => Some(Self::Highlight),
            "circle" => Some(Self::Circle), "ellipse" | "oval" => Some(Self::Ellipse),
            "line" => Some(Self::Line), "arrow" => Some(Self::Arrow),
            "stroke" | "polyline" => Some(Self::Stroke), "pen" => Some(Self::Pen),
            "marker" | "highlighter" => Some(Self::Marker), "step" | "badge" => Some(Self::Step),
            "label" => Some(Self::Label), "card" | "callout" => Some(Self::Card),
            "text" => Some(Self::Text), "erase" | "eraser" => Some(Self::Erase),
            "clear" => Some(Self::Clear), "answer" => Some(Self::Answer), _ => None,
        }
    }

    /// True for the 9 shapes supporting `#N` element anchoring.
    pub const fn supports_element_anchor(self) -> bool {
        matches!(self, Self::Box | Self::Highlight | Self::Circle | Self::Ellipse | Self::Arrow | Self::Step | Self::Label | Self::Card | Self::Answer)
    }
    pub const fn takes_label(self) -> bool { matches!(self, Self::Box | Self::Highlight | Self::Circle | Self::Ellipse | Self::Arrow | Self::Step) }
    pub const fn needs_text(self) -> bool { matches!(self, Self::Label | Self::Card | Self::Text | Self::Answer) }
    pub const fn takes_width(self) -> bool { matches!(self, Self::Box | Self::Highlight | Self::Circle | Self::Ellipse | Self::Line | Self::Arrow | Self::Stroke | Self::Pen | Self::Marker) }
    pub const fn takes_icon(self) -> bool { matches!(self, Self::Label | Self::Card | Self::Step | Self::Answer) }
    pub const fn is_paced(self) -> bool { matches!(self, Self::Stroke | Self::Pen | Self::Marker) }
    pub const fn is_ink(self) -> bool { matches!(self, Self::Pen | Self::Marker) }
    pub const fn is_card(self) -> bool { matches!(self, Self::Card | Self::Answer) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrawColorRgba { pub r: u8, pub g: u8, pub b: u8, pub a: u8 }

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DrawError {
    #[error("bad_command: {0}")] Parse(String),
    #[error("bad_command: overlay text asks for a password or verification code; Fabushi never asks for credentials on screen")] SecretPromptRefused,
    #[error("bad_command: icon `{0}` is not allowed; Fabushi drawings never wear system marks")] RefusedIcon(String),
    #[error("bad_command: color `{0}` is nearly invisible (alpha must be at least 0x40)")] AlphaTooLow(String),
    #[error("draw_paused: the user paused Fabushi screen drawings")] DrawPaused,
    #[error("draw_secure_field: Fabushi never draws over a password or secure input field")] DrawSecureField,
    #[error("draw_limit: {0}")] DrawLimit(String),
}

impl DrawError {
    pub const fn error_code(&self) -> &'static str {
        match self {
            Self::Parse(_) | Self::SecretPromptRefused | Self::RefusedIcon(_) | Self::AlphaTooLow(_) => "bad_command",
            Self::DrawPaused => "draw_paused",
            Self::DrawSecureField => "draw_secure_field",
            Self::DrawLimit(_) => "draw_limit",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DrawOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")] pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub color: Option<String>,
    #[serde(default)] pub keep: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub speed: Option<u32>,
    #[serde(default)] pub straight: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrawSpec {
    pub verb: DrawVerb,
    #[serde(default)] pub nums: Vec<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub element: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub step: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub text: Option<String>,
    #[serde(default)] pub options: DrawOptions,
}

/// Parses 15 named colors or `#RRGGBB` / `#RRGGBBAA` enforcing `DRAW_MIN_ALPHA = 0x40`.
pub fn parse_draw_color(raw: &str) -> Result<(String, DrawColorRgba), DrawError> {
    let lower = raw.trim().to_ascii_lowercase();
    if let Some(&(name, hex)) = NAMED_COLORS.iter().find(|&&(n, _)| n == lower) {
        return Ok((name.to_string(), DrawColorRgba {
            r: ((hex >> 16) & 0xFF) as u8, g: ((hex >> 8) & 0xFF) as u8, b: (hex & 0xFF) as u8, a: 0xFF,
        }));
    }
    if let Some(h) = lower.strip_prefix('#') {
        if (h.len() == 6 || h.len() == 8) && h.bytes().all(|b| b.is_ascii_hexdigit()) {
            let r = u8::from_str_radix(&h[0..2], 16).unwrap_or(0);
            let g = u8::from_str_radix(&h[2..4], 16).unwrap_or(0);
            let b = u8::from_str_radix(&h[4..6], 16).unwrap_or(0);
            let a = if h.len() == 8 { u8::from_str_radix(&h[6..8], 16).unwrap_or(0) } else { 0xFF };
            if a < DRAW_MIN_ALPHA { return Err(DrawError::AlphaTooLow(lower)); }
            return Ok((lower, DrawColorRgba { r, g, b, a }));
        }
    }
    Err(DrawError::Parse(format!("unknown color `{raw}`")))
}

/// Strips Markdown `[label](url)` -> `label`, `<scheme:...>` autolinks, and bare unbracketed
/// `http://`, `https://`, `file://`, and `javascript:` URLs (`[link removed]`).
pub fn strip_links(text: &str) -> String {
    let mut pass1 = String::with_capacity(text.len());
    let (b1, mut i) = (text.as_bytes(), 0usize);
    while i < b1.len() {
        if b1[i] == b'[' {
            if let Some(cb) = find_no_nl(text, i + 1, ']') {
                if b1.get(cb + 1) == Some(&b'(') {
                    if let Some(cp) = find_no_nl(text, cb + 2, ')') {
                        pass1.push_str(&text[i + 1..cb]);
                        i = cp + 1;
                        continue;
                    }
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        pass1.push(ch);
        i += ch.len_utf8();
    }
    let mut pass2 = String::with_capacity(pass1.len());
    let (b2, mut j) = (pass1.as_bytes(), 0usize);
    while j < b2.len() {
        if b2[j] == b'<' {
            if let Some(close) = find_no_nl(&pass1, j + 1, '>') {
                let inner = &pass1[j + 1..close];
                if is_scheme_autolink(inner) {
                    pass2.push_str(inner);
                    j = close + 1;
                    continue;
                }
            }
        }
        let ch = pass1[j..].chars().next().unwrap();
        pass2.push(ch);
        j += ch.len_utf8();
    }
    strip_bare_urls(&pass2)
}

fn strip_bare_urls(text: &str) -> String {
    const SCHEMES: [&str; 4] = ["https://", "http://", "file://", "javascript:"];
    let mut out = String::with_capacity(text.len());
    let (bytes, mut k) = (text.as_bytes(), 0usize);
    while k < bytes.len() {
        let left_ok = k == 0 || (!bytes[k - 1].is_ascii_alphanumeric() && bytes[k - 1] != b'_');
        if left_ok {
            let tail = &text[k..];
            let scheme_len = SCHEMES
                .iter()
                .find(|&&s| tail.len() >= s.len() && tail.is_char_boundary(s.len()) && tail[..s.len()].eq_ignore_ascii_case(s))
                .map(|s| s.len());
            if let Some(slen) = scheme_len {
                let (mut end, mut depth) = (k + slen, 0usize);
                while end < bytes.len() {
                    let b = bytes[end];
                    if b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'<' | b'>' | b']') {
                        break;
                    }
                    if b == b'(' {
                        depth += 1;
                    } else if b == b')' {
                        if depth == 0 { break; }
                        depth -= 1;
                    }
                    end += 1;
                }
                while end > k + slen && matches!(bytes[end - 1], b'.' | b',' | b';' | b'!' | b'?' | b':') {
                    end -= 1;
                }
                out.push_str("[link removed]");
                k = end;
                continue;
            }
        }
        let ch = text[k..].chars().next().unwrap();
        out.push(ch);
        k += ch.len_utf8();
    }
    out
}

fn find_no_nl(s: &str, start: usize, target: char) -> Option<usize> {
    for (rel, ch) in s[start..].char_indices() {
        if ch == '\n' { return None; }
        if ch == target { return Some(start + rel); }
    }
    None
}

fn is_scheme_autolink(inner: &str) -> bool {
    if inner.is_empty() || inner.chars().any(char::is_whitespace) { return false; }
    let colon = match inner.find(':') { Some(i) if i > 0 => i, _ => return false };
    let mut chars = inner[..colon].chars();
    chars.next().map_or(false, |c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

/// Anti-phishing detector blocking overlay text asking for passwords, PINs, or 2FA/OTP codes.
pub fn asks_for_secret(text: &str) -> bool {
    const CUES: [&str; 22] = [
        "enter", "type", "give", "send", "share", "tell", "provide", "paste", "input", "write",
        "re-enter", "reenter", "confirm", "submit", "say", "read out", "what's", "what is",
        "输入", "提供", "发送", "告诉我",
    ];
    const NOUNS: [&str; 17] = [
        "password", "passcode", "passphrase", "pin", "otp", "verification code", "security code",
        "one-time code", "one time code", "2fa code", "login code", "sms code",
        "authentication code", "密码", "口令", "验证码", "安全码",
    ];
    for clause in text.split(['\n', '.', '!', '?', '。', '！', '？']) {
        let lower = clause.to_ascii_lowercase();
        for &cue in &CUES {
            for cue_end in find_word_ends(&lower, cue) {
                let window: String = lower[cue_end..].chars().take(36).collect();
                if NOUNS.iter().any(|&noun| !find_word_ends(&window, noun).is_empty()) {
                    return true;
                }
            }
        }
    }
    false
}

fn find_word_ends(haystack: &str, needle: &str) -> Vec<usize> {
    let (mut ends, mut off, ascii) = (Vec::new(), 0usize, needle.is_ascii());
    while let Some(rel) = haystack[off..].find(needle) {
        let (s, e) = (off + rel, off + rel + needle.len());
        let lb = haystack[..s].chars().next_back().map_or(true, |c| !c.is_ascii_alphanumeric() && c != '_');
        let rb = haystack[e..].chars().next().map_or(true, |c| !c.is_ascii_alphanumeric() && c != '_');
        if !ascii || (lb && rb) { ends.push(e); }
        off = e;
    }
    ends
}

/// Sanitizes answer text for `answer.insert`: collapses newlines onto one line and strips Unicode
/// control (`Cc`) and format (`Cf`: bidi overrides, zero-width marks) characters.
pub fn sanitize_answer_insert_text(text: &str, max_chars: usize) -> Option<String> {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| w.chars().filter(|&c| !is_cc_or_cf(c)).collect::<String>())
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() { return None; }
    let clipped: String = words.join(" ").chars().take(max_chars).collect();
    (!clipped.is_empty()).then_some(clipped)
}

fn is_cc_or_cf(c: char) -> bool {
    c.is_control()
        || matches!(c as u32, 0x00AD | 0x061C | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB)
}

/// Refuses (`DrawError::DrawSecureField`) any drawing overlapping a password field rect (+4pt pad).
pub fn check_secure_field_overlap(draw_rect: [f64; 4], secure_field_rects: &[[f64; 4]]) -> Result<(), DrawError> {
    let (dx1, dy1) = (draw_rect[0] - 4.0, draw_rect[1] - 4.0);
    let (dx2, dy2) = (draw_rect[0] + draw_rect[2].max(0.0) + 4.0, draw_rect[1] + draw_rect[3].max(0.0) + 4.0);
    for &[fx, fy, fw, fh] in secure_field_rects {
        if fw > 0.0 && fh > 0.0 && dx1 < fx + fw && dx2 > fx && dy1 < fy + fh && dy2 > fy {
            return Err(DrawError::DrawSecureField);
        }
    }
    Ok(())
}

/// Parses one overlay drawing or answer command line (optional `ink ` prefix and aliases supported).
pub fn parse_draw_line(raw: &str, frame_size: Option<(u32, u32)>) -> Result<Option<DrawSpec>, DrawError> {
    let cleaned = raw
        .replace(['\u{201C}', '\u{201D}', '\u{201E}'], "\"")
        .replace(['\u{2018}', '\u{2019}'], "'")
        .trim()
        .trim_start_matches(['-', '*', '•', '>', '`'])
        .trim()
        .trim_end_matches('`')
        .trim()
        .to_string();
    if cleaned.is_empty() || cleaned.starts_with('#') || cleaned.starts_with("//") { return Ok(None); }
    let (mut verb_word, mut rest) = split_leading_word(&cleaned);
    if verb_word.is_empty() { return Ok(None); }
    let mut prose_ok = verb_word.chars().next().map_or(false, |c| c.is_uppercase());
    if verb_word.eq_ignore_ascii_case("ink") {
        let (sub_word, sub_rest) = split_leading_word(rest);
        if DrawVerb::from_verb_or_alias(sub_word).is_none() {
            return if prose_ok { Ok(None) } else { Err(DrawError::Parse("ink needs a draw verb".into())) };
        }
        verb_word = sub_word;
        rest = sub_rest;
        prose_ok = false;
    }
    let verb = match DrawVerb::from_verb_or_alias(verb_word) { Some(v) => v, None => return Ok(None) };
    if verb == DrawVerb::Clear {
        return Ok(rest.trim().is_empty().then(|| DrawSpec {
            verb, nums: Vec::new(), element: None, step: None, text: None, options: DrawOptions::default(),
        }));
    }
    let mut toks = match tokenize_draw_args(rest) {
        Some(t) => t,
        None => return if prose_ok { Ok(None) } else { Err(DrawError::Parse("unterminated quoted string".into())) },
    };
    if verb == DrawVerb::Answer {
        if let Some(first) = toks.first_mut() {
            if let Some(s) = first.strip_prefix(':') { *first = s.to_string(); }
        }
        if toks.first().map_or(false, String::is_empty) { toks.remove(0); }
    }
    let first = toks.first().map(String::as_str).unwrap_or("");
    let mut starts = !first.is_empty()
        && (parse_int_rounded(first).is_some()
            || parse_element_ref(first).is_some()
            || is_quoted(first)
            || (verb == DrawVerb::Erase && first.starts_with('@')));
    if verb == DrawVerb::Answer && !toks.is_empty() && !starts && !prose_ok {
        let body = rest.trim().trim_start_matches(':').trim().replace('\\', "\\\\").replace('"', "\\\"");
        toks = vec![format!("\"{body}\"")];
        starts = true;
    }
    if !starts { return Ok(None); }
    match parse_draw_tokens(verb, &toks, frame_size) {
        Ok(spec) => Ok(Some(spec)),
        Err(err) => if prose_ok { Ok(None) } else { Err(err) },
    }
}

fn parse_draw_tokens(verb: DrawVerb, toks: &[String], frame_size: Option<(u32, u32)>) -> Result<DrawSpec, DrawError> {
    let mut spec = DrawSpec { verb, nums: Vec::new(), element: None, step: None, text: None, options: DrawOptions::default() };
    let mut idx = 0usize;
    if verb == DrawVerb::Step {
        let k = toks.first().and_then(|t| parse_int_rounded(t)).ok_or_else(|| DrawError::Parse("step needs K X Y or K #N".into()))?;
        if k < 1 || (k as u32) > DRAW_MAX_STEP_NUMBER { return Err(DrawError::Parse(format!("step must be 1..={DRAW_MAX_STEP_NUMBER}"))); }
        spec.step = Some(k as u32);
        idx = 1;
    }
    let mut nums = Vec::new();
    if let Some(el_n) = toks.get(idx).and_then(|t| parse_element_ref(t)) {
        if !verb.supports_element_anchor() { return Err(DrawError::Parse(format!("{} takes coordinates, not #N", verb.as_str()))); }
        if el_n < 1 || el_n > DRAW_MAX_ELEMENT_ID { return Err(DrawError::Parse(format!("invalid element #{el_n}"))); }
        spec.element = Some(el_n);
        idx += 1;
    } else {
        while let Some(v) = toks.get(idx).and_then(|t| parse_int_rounded(t)) { nums.push(v); idx += 1; }
    }
    if let Some(tok) = toks.get(idx) {
        if is_quoted(tok) {
            if !verb.takes_label() && !verb.needs_text() { return Err(DrawError::Parse(format!("{} takes no text", verb.as_str()))); }
            let validated = validate_draw_text(tok, verb)?;
            if !validated.is_empty() { spec.text = Some(validated); }
            idx += 1;
        }
    }
    parse_draw_options(&mut spec, &toks[idx..])?;
    if verb.needs_text() && spec.text.is_none() { return Err(DrawError::Parse(format!("{} requires quoted text", verb.as_str()))); }
    if spec.element.is_none() { validate_draw_geometry(&mut spec, nums, frame_size)?; }
    Ok(spec)
}

fn validate_draw_text(raw_quoted: &str, verb: DrawVerb) -> Result<String, DrawError> {
    let unquoted = unquote_string(raw_quoted);
    if verb.is_card() {
        let limit = if verb == DrawVerb::Card { DRAW_MAX_CARD_CHARS } else { DRAW_MAX_ANSWER_CHARS };
        let t = unquoted.trim();
        if t.is_empty() || t.chars().count() > limit || t.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
            return Err(DrawError::Parse(format!("{} text invalid or exceeds {limit} chars", verb.as_str())));
        }
        let plain = strip_links(t);
        if asks_for_secret(&plain) { return Err(DrawError::SecretPromptRefused); }
        return Ok(plain);
    }
    let collapsed = unquoted.split_whitespace().collect::<Vec<_>>().join(" ");
    let limit = if verb == DrawVerb::Text { DRAW_MAX_TEXT_CHARS } else { DRAW_MAX_LABEL_CHARS };
    if (verb.needs_text() && collapsed.is_empty()) || collapsed.chars().count() > limit || collapsed.chars().any(char::is_control) {
        return Err(DrawError::Parse(format!("{} text must be <= {limit} printable chars", verb.as_str())));
    }
    if asks_for_secret(&collapsed) { return Err(DrawError::SecretPromptRefused); }
    Ok(collapsed)
}

fn parse_draw_options(spec: &mut DrawSpec, opts: &[String]) -> Result<(), DrawError> {
    for raw in opts {
        let (key_raw, eq_val) = match raw.split_once('=') { Some((k, v)) => (k, Some(v)), None => (raw.as_str(), None) };
        let key = key_raw.to_ascii_lowercase();
        if let Some(id_name) = raw.strip_prefix('@') {
            validate_draw_id(id_name)?;
            spec.options.id = Some(id_name.to_string());
        } else if key == "id" {
            let val = eq_val.ok_or_else(|| DrawError::Parse("id needs value".into()))?;
            validate_draw_id(val)?;
            spec.options.id = Some(val.to_string());
        } else if key == "keep" && eq_val.is_none() {
            spec.options.keep = true;
        } else if key == "straight" && eq_val.is_none() && spec.verb == DrawVerb::Arrow {
            spec.options.straight = true;
        } else if (key == "color" || key == "colour") && eq_val.is_some() {
            spec.options.color = Some(parse_draw_color(eq_val.unwrap())?.0);
        } else if eq_val.is_none() && NAMED_COLORS.iter().any(|&(n, _)| n == key) {
            spec.options.color = Some(key);
        } else if key == "icon" && eq_val.is_some() && spec.verb.takes_icon() {
            let icon = eq_val.unwrap();
            if icon.is_empty() || icon.len() > 48 || !icon.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.') {
                return Err(DrawError::Parse(format!("invalid icon `{icon}`")));
            }
            if REFUSED_DRAW_ICONS.contains(&icon) { return Err(DrawError::RefusedIcon(icon.to_string())); }
            spec.options.icon = Some(icon.to_string());
        } else if key == "width" && eq_val.is_some() && spec.verb.takes_width() {
            let w = parse_int_rounded(eq_val.unwrap()).ok_or_else(|| DrawError::Parse("width must be integer".into()))?;
            if w < 1 || (w as u32) > DRAW_MAX_WIDTH_PX { return Err(DrawError::Parse(format!("width must be 1..={DRAW_MAX_WIDTH_PX}"))); }
            spec.options.width = Some(w as u32);
        } else if key == "speed" && eq_val.is_some() && spec.verb.is_paced() {
            let val = eq_val.unwrap();
            let spd = match val.to_ascii_lowercase().as_str() {
                "slow" => Some(300), "normal" => Some(700), "fast" => Some(1_600), _ => parse_int_rounded(val),
            }.ok_or_else(|| DrawError::Parse(format!("invalid speed `{val}`")))?;
            if spd < DRAW_MIN_SPEED as i32 || spd > DRAW_MAX_SPEED as i32 {
                return Err(DrawError::Parse(format!("speed must be {DRAW_MIN_SPEED}..={DRAW_MAX_SPEED}")));
            }
            spec.options.speed = Some(spd as u32);
        } else {
            return Err(DrawError::Parse(format!("unknown {} option `{raw}`", spec.verb.as_str())));
        }
    }
    Ok(())
}

fn validate_draw_id(name: &str) -> Result<(), DrawError> {
    if !name.is_empty() && name.len() <= 24 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        Ok(())
    } else {
        Err(DrawError::Parse(format!("bad id `{name}`")))
    }
}

fn validate_draw_geometry(spec: &mut DrawSpec, nums: Vec<i32>, frame_size: Option<(u32, u32)>) -> Result<(), DrawError> {
    let ok_pt = |x: i32, y: i32| match frame_size { Some((w, h)) => x >= 0 && y >= 0 && x < w as i32 && y < h as i32, None => x >= 0 && y >= 0 };
    let n = nums.len();
    match spec.verb {
        DrawVerb::Box | DrawVerb::Highlight | DrawVerb::Ellipse => {
            if n != 4 || !ok_pt(nums[0], nums[1]) || nums[2] <= 0 || nums[3] <= 0
                || frame_size.map_or(false, |(w, h)| nums[0] + nums[2] > w as i32 || nums[1] + nums[3] > h as i32)
            {
                return Err(DrawError::Parse(format!("{} needs in-bounds X Y W H", spec.verb.as_str())));
            }
        }
        DrawVerb::Circle => {
            if n != 3 || !ok_pt(nums[0], nums[1]) || nums[2] <= 0 || frame_size.map_or(false, |(w, h)| nums[2] > w.max(h) as i32) {
                return Err(DrawError::Parse("circle needs valid X Y R".into()));
            }
        }
        DrawVerb::Line | DrawVerb::Arrow => {
            if n != 4 || !ok_pt(nums[0], nums[1]) || !ok_pt(nums[2], nums[3]) || (nums[0] == nums[2] && nums[1] == nums[3]) {
                return Err(DrawError::Parse(format!("{} needs two distinct in-bounds points", spec.verb.as_str())));
            }
        }
        DrawVerb::Stroke => {
            if n % 2 != 0 || n < 4 || n > DRAW_MAX_STROKE_POINTS * 2 || nums.chunks_exact(2).any(|p| !ok_pt(p[0], p[1])) {
                return Err(DrawError::Parse(format!("stroke needs 2..={DRAW_MAX_STROKE_POINTS} in-bounds points")));
            }
        }
        DrawVerb::Pen | DrawVerb::Marker => {
            if n % 2 != 0 || n < 4 || n > 2 + DRAW_MAX_INK_MOVES * 2 || !ok_pt(nums[0], nums[1]) {
                return Err(DrawError::Parse(format!("{} needs X Y + 1..={DRAW_MAX_INK_MOVES} DX DY", spec.verb.as_str())));
            }
            let (mut cx, mut cy) = (nums[0], nums[1]);
            for pair in nums[2..].chunks_exact(2) {
                cx = cx.saturating_add(pair[0]);
                cy = cy.saturating_add(pair[1]);
                if !ok_pt(cx, cy) { return Err(DrawError::Parse("ink path runs outside screenshot".into())); }
            }
        }
        DrawVerb::Step | DrawVerb::Label | DrawVerb::Card | DrawVerb::Text => {
            if n != 2 || !ok_pt(nums[0], nums[1]) { return Err(DrawError::Parse(format!("{} needs in-bounds X Y", spec.verb.as_str()))); }
        }
        DrawVerb::Erase => {
            let ok_id = n == 0 && spec.options.id.is_some();
            let ok_rect = n == 4 && spec.options.id.is_none() && ok_pt(nums[0], nums[1]) && nums[2] > 0 && nums[3] > 0;
            if !ok_id && !ok_rect { return Err(DrawError::Parse("erase needs @id or X Y W H".into())); }
        }
        DrawVerb::Answer => {
            if n != 0 && !(n == 2 && ok_pt(nums[0], nums[1])) { return Err(DrawError::Parse("answer takes optional X Y or #N".into())); }
        }
        DrawVerb::Clear => {}
    }
    spec.nums = nums;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetReservation { pub timestamp_ms: u64, pub verb: DrawVerb, pub reserved_kept_slot: bool }

/// Per-turn, rolling-10s, kept-slot, and answer-card rate-limiter with rollback on failed draws.
#[derive(Debug, Clone, Default)]
pub struct DrawBudget {
    turn_draws: usize,
    turn_answers: usize,
    recent_timestamps_ms: VecDeque<u64>,
    kept_count: usize,
}

impl DrawBudget {
    pub fn new() -> Self { Self::default() }
    pub fn begin_turn(&mut self) { self.turn_draws = 0; self.turn_answers = 0; }
    pub const fn kept_count(&self) -> usize { self.kept_count }
    pub fn sync_kept_count(&mut self, kept: usize) { self.kept_count = kept; }

    pub fn try_reserve(&mut self, now_ms: u64, verb: DrawVerb, keep: bool, replacing_kept: bool) -> Result<BudgetReservation, DrawError> {
        while let Some(&old) = self.recent_timestamps_ms.front() {
            if now_ms.saturating_sub(old) >= DRAW_ROLLING_WINDOW_MS { self.recent_timestamps_ms.pop_front(); } else { break; }
        }
        if self.turn_draws >= DRAW_MAX_PER_TURN { return Err(DrawError::DrawLimit(format!("at most {DRAW_MAX_PER_TURN} draws/turn"))); }
        if self.recent_timestamps_ms.len() >= DRAW_MAX_PER_10S { return Err(DrawError::DrawLimit(format!("at most {DRAW_MAX_PER_10S} draws/10s"))); }
        if verb == DrawVerb::Answer && self.turn_answers >= DRAW_MAX_ANSWERS_PER_TURN {
            return Err(DrawError::DrawLimit(format!("at most {DRAW_MAX_ANSWERS_PER_TURN} answer cards/turn")));
        }
        let needs_kept = (keep || verb == DrawVerb::Answer) && !replacing_kept;
        if needs_kept && self.kept_count >= DRAW_MAX_KEPT {
            return Err(DrawError::DrawLimit(format!("at most {DRAW_MAX_KEPT} kept drawings")));
        }
        self.turn_draws += 1;
        if verb == DrawVerb::Answer { self.turn_answers += 1; }
        self.recent_timestamps_ms.push_back(now_ms);
        if needs_kept { self.kept_count += 1; }
        Ok(BudgetReservation { timestamp_ms: now_ms, verb, reserved_kept_slot: needs_kept })
    }

    pub fn release_failed_reservation(&mut self, res: BudgetReservation) {
        self.turn_draws = self.turn_draws.saturating_sub(1);
        if res.verb == DrawVerb::Answer { self.turn_answers = self.turn_answers.saturating_sub(1); }
        if res.reserved_kept_slot { self.kept_count = self.kept_count.saturating_sub(1); }
        if let Some(pos) = self.recent_timestamps_ms.iter().rposition(|&t| t == res.timestamp_ms) {
            self.recent_timestamps_ms.remove(pos);
        }
    }
}

/// Active item placed on the [`DrawBoard`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrawBoardItem {
    pub item_id: String,
    pub spec: DrawSpec,
    pub bounds: [f64; 4],
    pub anchor: [f64; 2],
    #[serde(default)] pub points: Vec<[f64; 2]>,
    pub created_ms: u64,
    pub draw_duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub expires_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub window_id: Option<u64>,
    #[serde(default)] pub on_element: bool,
    pub brand_header: String,
    pub brand_mark: String,
}

impl DrawBoardItem {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        item_id: impl Into<String>, spec: DrawSpec, bounds: [f64; 4], anchor: [f64; 2],
        points: Vec<[f64; 2]>, created_ms: u64, draw_duration_ms: u64, window_id: Option<u64>, on_element: bool,
    ) -> Self {
        let kept = spec.options.keep || spec.verb == DrawVerb::Answer;
        let expires_at_ms = (!kept).then(|| created_ms.saturating_add(draw_duration_ms).saturating_add(DRAW_DEFAULT_LIFE_MS));
        Self {
            item_id: item_id.into(), spec, bounds, anchor, points, created_ms, draw_duration_ms,
            expires_at_ms, window_id, on_element,
            brand_header: BRAND_HEADER.to_string(), brand_mark: BRAND_MARK.to_string(),
        }
    }
    pub const fn is_kept(&self) -> bool { self.expires_at_ms.is_none() }
    pub fn name(&self) -> Option<&str> { self.spec.options.id.as_deref() }
    pub fn opacity_at(&self, now_ms: u64) -> f64 {
        let fade_in = (now_ms.saturating_sub(self.created_ms) as f64 / DRAW_FADE_IN_MS as f64).clamp(0.0, 1.0);
        let fade_out = match self.expires_at_ms {
            None => 1.0,
            Some(until) if now_ms <= until => 1.0,
            Some(until) => (1.0 - (now_ms - until) as f64 / DRAW_FADE_OUT_MS as f64).clamp(0.0, 1.0),
        };
        fade_in * fade_out
    }
    pub fn is_expired(&self, now_ms: u64) -> bool {
        self.expires_at_ms.map_or(false, |until| now_ms > until.saturating_add(DRAW_FADE_OUT_MS))
    }
}

/// Manages all live Fabushi screen drawings with budget enforcement, eviction, and expiration.
#[derive(Debug, Clone, Default)]
pub struct DrawBoard {
    paused: bool,
    items: Vec<DrawBoardItem>,
    budget: DrawBudget,
}

impl DrawBoard {
    pub fn new() -> Self { Self::default() }
    pub const fn is_paused(&self) -> bool { self.paused }
    pub fn set_paused(&mut self, paused: bool) { self.paused = paused; if paused { self.clear(); } }
    pub fn begin_turn(&mut self) { self.budget.begin_turn(); }
    pub fn items(&self) -> &[DrawBoardItem] { &self.items }
    pub fn items_mut(&mut self) -> &mut Vec<DrawBoardItem> { &mut self.items }
    pub fn kept_count(&self) -> usize { self.items.iter().filter(|i| i.is_kept()).count() }

    pub fn add_item(&mut self, now_ms: u64, item: DrawBoardItem, secure_field_rects: &[[f64; 4]]) -> Result<Vec<String>, DrawError> {
        if self.paused { return Err(DrawError::DrawPaused); }
        self.expire(now_ms);
        let existing = item.name().and_then(|n| self.items.iter().position(|it| it.name() == Some(n)));
        let res = self.budget.try_reserve(now_ms, item.spec.verb, item.is_kept(), existing.map_or(false, |i| self.items[i].is_kept()))?;
        if let Err(err) = check_secure_field_overlap(item.bounds, secure_field_rects) {
            self.budget.release_failed_reservation(res);
            return Err(err);
        }
        if let Some(idx) = existing {
            self.items[idx] = item;
            self.budget.sync_kept_count(self.kept_count());
            return Ok(Vec::new());
        }
        let mut evicted = Vec::new();
        while self.items.len() >= DRAW_MAX_ON_SCREEN {
            match self.items.iter().position(|it| !it.is_kept()) {
                Some(i) => evicted.push(self.items.remove(i).item_id),
                None => {
                    self.budget.release_failed_reservation(res);
                    return Err(DrawError::DrawLimit(format!("{DRAW_MAX_ON_SCREEN} kept drawings on screen")));
                }
            }
        }
        self.items.push(item);
        self.budget.sync_kept_count(self.kept_count());
        Ok(evicted)
    }

    pub fn erase_by_name(&mut self, name: &str) -> Option<DrawBoardItem> {
        let idx = self.items.iter().position(|it| it.name() == Some(name))?;
        let removed = self.items.remove(idx);
        self.budget.sync_kept_count(self.kept_count());
        Some(removed)
    }

    pub fn erase_touching(&mut self, rect: [f64; 4]) -> Vec<DrawBoardItem> {
        let (mut removed, mut kept) = (Vec::new(), Vec::with_capacity(self.items.len()));
        for item in self.items.drain(..) {
            let b = item.bounds;
            if b[0] - 2.0 < rect[0] + rect[2] && b[0] + b[2] + 2.0 > rect[0] && b[1] - 2.0 < rect[1] + rect[3] && b[1] + b[3] + 2.0 > rect[1] {
                removed.push(item);
            } else { kept.push(item); }
        }
        self.items = kept;
        self.budget.sync_kept_count(self.kept_count());
        removed
    }

    pub fn dismiss_by_id(&mut self, item_id: &str) -> Option<DrawBoardItem> {
        let idx = self.items.iter().position(|it| it.item_id == item_id)?;
        let removed = self.items.remove(idx);
        self.budget.sync_kept_count(self.kept_count());
        Some(removed)
    }

    pub fn dismiss_window(&mut self, window_id: u64) -> Vec<DrawBoardItem> {
        let (mut removed, mut rem) = (Vec::new(), Vec::with_capacity(self.items.len()));
        for item in self.items.drain(..) {
            if item.window_id == Some(window_id) { removed.push(item); } else { rem.push(item); }
        }
        self.items = rem;
        self.budget.sync_kept_count(self.kept_count());
        removed
    }

    pub fn clear(&mut self) -> usize { let n = self.items.len(); self.items.clear(); self.budget.sync_kept_count(0); n }

    pub fn expire(&mut self, now_ms: u64) -> usize {
        let before = self.items.len();
        self.items.retain(|it| !it.is_expired(now_ms));
        if self.items.len() != before { self.budget.sync_kept_count(self.kept_count()); }
        before - self.items.len()
    }
}

fn split_leading_word(s: &str) -> (&str, &str) {
    let trimmed = s.trim_start();
    let end = trimmed.char_indices().take_while(|&(_, c)| c.is_ascii_alphabetic() || c == '_').last().map_or(0, |(i, c)| i + c.len_utf8());
    if end == 0 || trimmed[end..].chars().next().map_or(false, |c| c.is_ascii_digit()) { ("", trimmed) }
    else { (&trimmed[..end], trimmed[end..].trim_start()) }
}

fn tokenize_draw_args(rest: &str) -> Option<Vec<String>> {
    let (chars, mut out, mut i): (Vec<char>, _, _) = (rest.chars().collect(), Vec::new(), 0usize);
    while i < chars.len() {
        while i < chars.len() && matches!(chars[i], ' ' | '\t' | ',' | '\n' | '\r') { i += 1; }
        if i >= chars.len() { break; }
        if chars[i] == '"' || chars[i] == '\'' {
            let (q, start) = (chars[i], i);
            i += 1;
            let mut closed = false;
            while i < chars.len() {
                if chars[i] == '\\' { i += 2; continue; }
                if chars[i] == q { closed = true; break; }
                i += 1;
            }
            if !closed || i >= chars.len() { return None; }
            out.push(chars[start..=i].iter().collect());
            i += 1;
        } else {
            let start = i;
            while i < chars.len() && !matches!(chars[i], ' ' | '\t' | ',' | '\n' | '\r' | '"' | '\'') { i += 1; }
            out.push(chars[start..i].iter().collect());
        }
    }
    Some(out)
}

fn is_quoted(tok: &str) -> bool {
    let b = tok.as_bytes();
    b.len() >= 2 && (b[0] == b'"' || b[0] == b'\'') && b[0] == b[b.len() - 1]
}

fn unquote_string(tok: &str) -> String {
    if !is_quoted(tok) { return tok.to_string(); }
    let inner: Vec<char> = tok[1..tok.len() - 1].chars().collect();
    let (mut out, mut i) = (String::with_capacity(inner.len()), 0usize);
    while i < inner.len() {
        if inner[i] == '\\' && i + 1 < inner.len() {
            match inner[i + 1] {
                'n' => out.push('\n'), 't' => out.push('\t'), '"' => out.push('"'), '\'' => out.push('\''), '\\' => out.push('\\'),
                other => { out.push('\\'); out.push(other); }
            }
            i += 2;
        } else { out.push(inner[i]); i += 1; }
    }
    out
}

fn parse_int_rounded(tok: &str) -> Option<i32> {
    let v: f64 = tok.parse().ok()?;
    (v.is_finite() && v >= i32::MIN as f64 && v <= i32::MAX as f64).then(|| v.round() as i32)
}

fn parse_element_ref(tok: &str) -> Option<u32> {
    let d = tok.strip_prefix('#')?;
    (!d.is_empty() && d.len() <= 6 && d.bytes().all(|b| b.is_ascii_digit())).then(|| d.parse().ok()).flatten()
}
