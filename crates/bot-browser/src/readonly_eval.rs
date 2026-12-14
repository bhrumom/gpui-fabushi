//! Isolated-world read-only DOM Proxy evaluator (`evaluate_readonly_isolated`).
//!
//! Security properties:
//! - Executes inside a dedicated V8 Isolated World (`eval_observer_js` -> `Page.createIsolatedWorld`),
//!   eliminating `new Function` (CSP-safe) and preventing webpage main-world tampering.
//! - Shadows dangerous globals (`fetch`, `XMLHttpRequest`, `WebSocket`, `EventSource`, `localStorage`,
//!   `sessionStorage`, `indexedDB`, `cookieStore`, `credentials`, `clipboard`, `Function`, `eval`).
//! - Wraps `document` and `window` in recursive read-only `Proxy` objects that block mutations,
//!   block `document.cookie`, and mask sensitive inputs (`password`, `otp`, `totp`, `token`, `cvv`,
//!   card fields) to `"[REDACTED]"`.
//! - Caps output size (`MAX_READONLY_EVAL_OUTPUT_BYTES`) and redacts secret tokens in the returned
//!   value before passing anything to an LLM.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backend::BrowserSessionBackend;
use crate::types::BotBrowserError;

/// Isolated world name for read-only evaluation (shares isolated observer sandbox when executed
/// via `eval_observer_js`).
pub const FABUSHI_READONLY_EVAL_ISOLATED_WORLD_NAME: &str = "fabushi_readonly_eval";

/// Maximum accepted JS expression size for read-only evaluation (16 KiB).
pub const MAX_READONLY_EVAL_EXPRESSION_BYTES: usize = 16 * 1024;

/// Maximum serialized output size returned to callers (32 KiB).
pub const MAX_READONLY_EVAL_OUTPUT_BYTES: usize = 32 * 1024;

/// Sanitized, bounded result from [`evaluate_readonly_isolated_on_backend`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadOnlyEvalResult {
    pub value: Value,
    pub text: String,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub redacted_count: usize,
}

const BLOCKED_EVAL_SUBSTRINGS: &[(&str, &str)] = &[
    ("document.cookie", "reading document.cookie is prohibited"),
    ("cookiestore", "accessing cookieStore is prohibited"),
    ("localstorage", "accessing localStorage is prohibited"),
    ("sessionstorage", "accessing sessionStorage is prohibited"),
    ("indexeddb", "accessing indexedDB is prohibited"),
    ("navigator.credentials", "accessing navigator.credentials is prohibited"),
    ("navigator.clipboard", "accessing navigator.clipboard is prohibited"),
    ("xmlhttprequest", "network requests via XMLHttpRequest are prohibited"),
    ("new websocket", "network sockets via WebSocket are prohibited"),
    ("new eventsource", "network streams via EventSource are prohibited"),
    ("sendbeacon", "network beacons via sendBeacon are prohibited"),
    ("new function", "dynamic code compilation via new Function is prohibited"),
    ("constructor.constructor", "sandbox escape via constructor chain is prohibited"),
    ("__proto__", "prototype traversal via __proto__ is prohibited"),
    ("getprototypeof", "prototype inspection via getPrototypeOf is prohibited"),
    ("setprototypeof", "prototype mutation via setPrototypeOf is prohibited"),
    ("reflect.construct", "sandbox escape via Reflect.construct is prohibited"),
    ("reflect.apply", "sandbox escape via Reflect.apply is prohibited"),
    ("__lookupgetter__", "prototype traversal via __lookupGetter__ is prohibited"),
    ("__definegetter__", "prototype mutation via __defineGetter__ is prohibited"),
    ("defineproperty", "property redefinition via defineProperty is prohibited"),
    ("defineproperties", "property redefinition via defineProperties is prohibited"),
    ("getownpropertydescriptor", "descriptor inspection via getOwnPropertyDescriptor is prohibited"),
    ("importscripts", "script loading via importScripts is prohibited"),
];

const BLOCKED_CALL_IDENTIFIERS: &[(&str, &str)] = &[
    ("fetch", "network requests via fetch() are prohibited"),
    ("eval", "dynamic evaluation via eval() is prohibited"),
    ("function", "dynamic compilation via Function() is prohibited"),
    ("import", "dynamic import() is prohibited"),
];

const BLOCKED_ESCAPE_PROPERTIES: &[(&str, &str)] = &[
    ("constructor", "sandbox escape via constructor property is prohibited"),
    ("__proto__", "prototype traversal via __proto__ is prohibited"),
    ("prototype", "prototype access is prohibited"),
    ("getprototypeof", "prototype inspection via getPrototypeOf is prohibited"),
    ("setprototypeof", "prototype mutation via setPrototypeOf is prohibited"),
    ("cookie", "reading cookie is prohibited"),
    ("cookiestore", "accessing cookieStore is prohibited"),
    ("localstorage", "accessing localStorage is prohibited"),
    ("sessionstorage", "accessing sessionStorage is prohibited"),
    ("indexeddb", "accessing indexedDB is prohibited"),
    ("importscripts", "script loading via importScripts is prohibited"),
    ("eval", "dynamic evaluation via eval is prohibited"),
];

/// Validates that `expression` is non-empty, size-bounded, syntactically balanced (preventing
/// wrapper breakout), and free of blocked storage/network/escape primitives.
pub fn validate_readonly_eval_expression(expression: &str) -> Result<(), BotBrowserError> {
    let trimmed = expression.trim();
    if trimmed.is_empty() {
        return Err(BotBrowserError::PermissionDenied(
            "readonly evaluate expression cannot be empty".to_string(),
        ));
    }
    if trimmed.len() > MAX_READONLY_EVAL_EXPRESSION_BYTES {
        return Err(BotBrowserError::PermissionDenied(format!(
            "readonly evaluate expression exceeds {MAX_READONLY_EVAL_EXPRESSION_BYTES} byte limit"
        )));
    }
    if trimmed.contains('\0') {
        return Err(BotBrowserError::PermissionDenied(
            "readonly evaluate expression must not contain NUL bytes".to_string(),
        ));
    }

    let lower = trimmed.to_ascii_lowercase();
    for (needle, reason) in BLOCKED_EVAL_SUBSTRINGS {
        if lower.contains(needle) {
            return Err(BotBrowserError::PermissionDenied(format!(
                "blocked readonly evaluate expression: {reason}"
            )));
        }
    }

    for (ident, reason) in BLOCKED_CALL_IDENTIFIERS {
        if contains_call_identifier(&lower, ident) {
            return Err(BotBrowserError::PermissionDenied(format!(
                "blocked readonly evaluate expression: {reason}"
            )));
        }
    }

    if contains_property_access_identifier(&lower, "constructor")
        || contains_property_access_identifier(&lower, "prototype")
    {
        return Err(BotBrowserError::PermissionDenied(
            "blocked readonly evaluate expression: prototype/constructor access is prohibited"
                .to_string(),
        ));
    }

    // Detect bracket string-concatenation or escape-sequence obfuscation such as
    // `(() => {})["const"+"ructor"]` or `obj["\u0063onstructor"]`.
    check_obfuscated_escape_literals(trimmed)?;

    check_balanced_js_delimiters(trimmed)?;
    Ok(())
}

fn is_js_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn contains_call_identifier(lower: &str, ident: &str) -> bool {
    let bytes = lower.as_bytes();
    let needle = ident.as_bytes();
    let mut pos = 0usize;
    while pos + needle.len() <= bytes.len() {
        if let Some(found) = lower[pos..].find(ident) {
            let start = pos + found;
            let end = start + needle.len();
            let before_ok = start == 0 || !is_js_ident_byte(bytes[start - 1]);
            if before_ok {
                let mut rest = end;
                while rest < bytes.len() && bytes[rest].is_ascii_whitespace() {
                    rest += 1;
                }
                if rest < bytes.len() && bytes[rest] == b'(' {
                    return true;
                }
            }
            pos = end;
        } else {
            break;
        }
    }
    false
}

/// Checks for direct `.ident` or `?.ident` property access outside identifier continuations.
fn contains_property_access_identifier(lower: &str, ident: &str) -> bool {
    let bytes = lower.as_bytes();
    let needle = ident.as_bytes();
    let mut pos = 0usize;
    while pos + needle.len() <= bytes.len() {
        if let Some(found) = lower[pos..].find(ident) {
            let start = pos + found;
            let end = start + needle.len();
            let after_ok = end == bytes.len() || !is_js_ident_byte(bytes[end]);
            if after_ok && start > 0 {
                let mut prev = start;
                while prev > 0 && bytes[prev - 1].is_ascii_whitespace() {
                    prev -= 1;
                }
                if prev > 0 && bytes[prev - 1] == b'.' {
                    return true;
                }
            }
            pos = end;
        } else {
            break;
        }
    }
    false
}

/// Decodes JS string literal escapes (`\uXXXX`, `\u{...}`, `\xXX`, `\.`) and checks adjacent
/// concatenated string literals (e.g. `"const" + "ructor"`, `'__pro' + 'to__'`) inside brackets
/// or property computations so obfuscated constructor/prototype escapes are statically rejected.
fn check_obfuscated_escape_literals(src: &str) -> Result<(), BotBrowserError> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let mut folded_runs: Vec<String> = Vec::new();
    let mut current_run = String::new();
    let mut saw_string_in_run = false;

    while i < chars.len() {
        let ch = chars[i];
        // Skip comments
        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }
        if ch == '\'' || ch == '"' || ch == '`' {
            let quote = ch;
            i += 1;
            let mut decoded = String::new();
            while i < chars.len() && chars[i] != quote {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                    match chars[i] {
                        'x' if i + 2 < chars.len() => {
                            let hex: String = chars[i + 1..=i + 2].iter().collect();
                            if let Ok(code) = u32::from_str_radix(&hex, 16) {
                                if let Some(c) = char::from_u32(code) {
                                    decoded.push(c);
                                }
                            }
                            i += 3;
                        }
                        'u' if i + 1 < chars.len() && chars[i + 1] == '{' => {
                            let mut j = i + 2;
                            while j < chars.len() && chars[j] != '}' {
                                j += 1;
                            }
                            let hex: String = chars[i + 2..j].iter().collect();
                            if let Ok(code) = u32::from_str_radix(&hex, 16) {
                                if let Some(c) = char::from_u32(code) {
                                    decoded.push(c);
                                }
                            }
                            i = (j + 1).min(chars.len());
                        }
                        'u' if i + 4 < chars.len() => {
                            let hex: String = chars[i + 1..=i + 4].iter().collect();
                            if let Ok(code) = u32::from_str_radix(&hex, 16) {
                                if let Some(c) = char::from_u32(code) {
                                    decoded.push(c);
                                }
                            }
                            i += 5;
                        }
                        other => {
                            decoded.push(other);
                            i += 1;
                        }
                    }
                } else {
                    decoded.push(chars[i]);
                    i += 1;
                }
            }
            if i < chars.len() && chars[i] == quote {
                i += 1;
            }
            current_run.push_str(&decoded);
            saw_string_in_run = true;
            // Allow whitespace + `+` (or `,` for `['const','ructor'].join('')`) to chain literals
            let mut j = i;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && (chars[j] == '+' || chars[j] == ',') {
                let mut k = j + 1;
                while k < chars.len() && chars[k].is_whitespace() {
                    k += 1;
                }
                if k < chars.len() && matches!(chars[k], '\'' | '"' | '`') {
                    i = k;
                    continue;
                }
            }
            if saw_string_in_run {
                folded_runs.push(std::mem::take(&mut current_run));
                saw_string_in_run = false;
            }
            continue;
        }
        i += 1;
    }
    if saw_string_in_run && !current_run.is_empty() {
        folded_runs.push(current_run);
    }

    for run in folded_runs {
        let lower_run = run.to_ascii_lowercase();
        for (prop, reason) in BLOCKED_ESCAPE_PROPERTIES {
            if lower_run == *prop
                || (matches!(
                    *prop,
                    "constructor" | "__proto__" | "getprototypeof" | "setprototypeof" | "cookiestore"
                ) && lower_run.contains(prop))
            {
                return Err(BotBrowserError::PermissionDenied(format!(
                    "blocked readonly evaluate expression: {reason}"
                )));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BraceFrame {
    Paren,
    Bracket,
    Brace,
    TemplateExpr,
}

fn is_regex_preceding_keyword(word: &str) -> bool {
    matches!(
        word,
        "return"
            | "typeof"
            | "void"
            | "delete"
            | "in"
            | "instanceof"
            | "new"
            | "case"
            | "throw"
            | "yield"
            | "await"
            | "of"
            | "else"
            | "do"
    )
}

/// Ensures quotes, template literal `${...}` interpolations, regex literals `/.../`, comments,
/// parentheses, brackets, and braces are balanced so an expression cannot break out of the
/// shadowed read-only proxy IIFE wrapper.
fn check_balanced_js_delimiters(src: &str) -> Result<(), BotBrowserError> {
    let chars: Vec<char> = src.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    let mut stack: Vec<BraceFrame> = Vec::new();
    let mut in_template = false;
    let mut can_start_regex = true;

    while i < len {
        if in_template {
            let ch = chars[i];
            if ch == '\\' {
                i += 2;
                if i > len {
                    return Err(BotBrowserError::PermissionDenied(
                        "readonly evaluate expression has unterminated template escape".to_string(),
                    ));
                }
                continue;
            }
            if ch == '$' && i + 1 < len && chars[i + 1] == '{' {
                stack.push(BraceFrame::TemplateExpr);
                in_template = false;
                can_start_regex = true;
                i += 2;
                continue;
            }
            if ch == '`' {
                in_template = false;
                can_start_regex = false;
                i += 1;
                continue;
            }
            i += 1;
            continue;
        }

        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }

        // Line comment
        if ch == '/' && i + 1 < len && chars[i + 1] == '/' {
            i += 2;
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // Block comment
        if ch == '/' && i + 1 < len && chars[i + 1] == '*' {
            i += 2;
            let mut closed = false;
            while i + 1 < len {
                if chars[i] == '*' && chars[i + 1] == '/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(BotBrowserError::PermissionDenied(
                    "readonly evaluate expression has unterminated block comment".to_string(),
                ));
            }
            continue;
        }
        // Regex literal when in expression-start position
        if ch == '/' && can_start_regex {
            i += 1;
            let mut in_char_class = false;
            let mut closed = false;
            while i < len {
                let rc = chars[i];
                if rc == '\n' || rc == '\r' {
                    break;
                }
                if rc == '\\' {
                    i += 2;
                    continue;
                }
                if rc == '[' {
                    in_char_class = true;
                    i += 1;
                    continue;
                }
                if rc == ']' && in_char_class {
                    in_char_class = false;
                    i += 1;
                    continue;
                }
                if rc == '/' && !in_char_class {
                    i += 1;
                    while i < len && chars[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(BotBrowserError::PermissionDenied(
                    "readonly evaluate expression has unterminated regex literal".to_string(),
                ));
            }
            can_start_regex = false;
            continue;
        }

        // Single / double quoted strings
        if ch == '\'' || ch == '"' {
            let quote = ch;
            i += 1;
            let mut closed = false;
            while i < len {
                let sc = chars[i];
                if sc == '\\' {
                    i += 2;
                    continue;
                }
                if sc == '\n' || sc == '\r' {
                    break;
                }
                if sc == quote {
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(BotBrowserError::PermissionDenied(
                    "readonly evaluate expression has unterminated string literal".to_string(),
                ));
            }
            can_start_regex = false;
            continue;
        }

        // Template literal start
        if ch == '`' {
            in_template = true;
            i += 1;
            continue;
        }

        // Identifiers / keywords
        if ch.is_ascii_alphabetic() || ch == '_' || ch == '$' {
            let start = i;
            i += 1;
            while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            can_start_regex = is_regex_preceding_keyword(&word);
            continue;
        }

        // Numbers
        if ch.is_ascii_digit() {
            i += 1;
            while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '_')
            {
                i += 1;
            }
            can_start_regex = false;
            continue;
        }

        match ch {
            '(' => {
                stack.push(BraceFrame::Paren);
                can_start_regex = true;
            }
            '[' => {
                stack.push(BraceFrame::Bracket);
                can_start_regex = true;
            }
            '{' => {
                stack.push(BraceFrame::Brace);
                can_start_regex = true;
            }
            ')' => {
                if stack.pop() != Some(BraceFrame::Paren) {
                    return Err(BotBrowserError::PermissionDenied(
                        "readonly evaluate expression has unbalanced ')'".to_string(),
                    ));
                }
                can_start_regex = false;
            }
            ']' => {
                if stack.pop() != Some(BraceFrame::Bracket) {
                    return Err(BotBrowserError::PermissionDenied(
                        "readonly evaluate expression has unbalanced ']'".to_string(),
                    ));
                }
                can_start_regex = false;
            }
            '}' => match stack.pop() {
                Some(BraceFrame::Brace) => {
                    can_start_regex = true;
                }
                Some(BraceFrame::TemplateExpr) => {
                    in_template = true;
                }
                _ => {
                    return Err(BotBrowserError::PermissionDenied(
                        "readonly evaluate expression has unbalanced '}'".to_string(),
                    ));
                }
            },
            '=' | ',' | ';' | ':' | '!' | '&' | '|' | '?' | '+' | '-' | '*' | '%' | '^' | '~'
            | '<' | '>' | '/' => {
                can_start_regex = true;
            }
            _ => {
                can_start_regex = false;
            }
        }
        i += 1;
    }

    if in_template || !stack.is_empty() {
        return Err(BotBrowserError::PermissionDenied(
            "readonly evaluate expression has unterminated string, comment, or delimiter"
                .to_string(),
        ));
    }
    Ok(())
}

/// Returns `true` when `src` is a JS statement block (contains a top-level `return` statement at
/// delimiter depth 0 — including multiline `\nreturn ...` — or starts with a statement keyword
/// like `const`/`let`/`var`/`if`/`for`/`while`/`try`/`switch`), rather than a single expression
/// such as `document.title` or an IIFE `(() => { return 1; })()`.
fn is_top_level_statement_block(src: &str) -> bool {
    let chars: Vec<char> = src.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    let mut stack: Vec<BraceFrame> = Vec::new();
    let mut in_template = false;
    let mut can_start_regex = true;
    let mut first_token = true;
    let mut prev_was_dot = false;

    while i < len {
        if in_template {
            let ch = chars[i];
            if ch == '\\' {
                i += 2;
                continue;
            }
            if ch == '$' && i + 1 < len && chars[i + 1] == '{' {
                stack.push(BraceFrame::TemplateExpr);
                in_template = false;
                can_start_regex = true;
                prev_was_dot = false;
                i += 2;
                continue;
            }
            if ch == '`' {
                in_template = false;
                can_start_regex = false;
            }
            i += 1;
            continue;
        }

        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '/' && i + 1 < len && chars[i + 1] == '/' {
            i += 2;
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && i + 1 < len && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < len && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        if ch == '/' && can_start_regex {
            i += 1;
            let mut in_cls = false;
            while i < len {
                let rc = chars[i];
                if rc == '\\' {
                    i += 2;
                    continue;
                }
                if rc == '[' {
                    in_cls = true;
                } else if rc == ']' {
                    in_cls = false;
                } else if rc == '/' && !in_cls {
                    i += 1;
                    while i < len && chars[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    break;
                }
                i += 1;
            }
            can_start_regex = false;
            first_token = false;
            prev_was_dot = false;
            continue;
        }
        if ch == '\'' || ch == '"' {
            let q = ch;
            i += 1;
            while i < len {
                if chars[i] == '\\' {
                    i += 2;
                    continue;
                }
                if chars[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            can_start_regex = false;
            first_token = false;
            prev_was_dot = false;
            continue;
        }
        if ch == '`' {
            in_template = true;
            first_token = false;
            prev_was_dot = false;
            i += 1;
            continue;
        }

        if ch.is_ascii_alphabetic() || ch == '_' || ch == '$' {
            let start = i;
            i += 1;
            while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if stack.is_empty() && !prev_was_dot {
                if word == "return" {
                    return true;
                }
                if first_token
                    && matches!(
                        word.as_str(),
                        "const" | "let" | "var" | "if" | "for" | "while" | "try" | "switch"
                    )
                {
                    return true;
                }
            }
            can_start_regex = is_regex_preceding_keyword(&word);
            first_token = false;
            prev_was_dot = false;
            continue;
        }

        first_token = false;
        prev_was_dot = ch == '.';
        match ch {
            '(' => {
                stack.push(BraceFrame::Paren);
                can_start_regex = true;
            }
            '[' => {
                stack.push(BraceFrame::Bracket);
                can_start_regex = true;
            }
            '{' => {
                stack.push(BraceFrame::Brace);
                can_start_regex = true;
            }
            ')' | ']' => {
                let _ = stack.pop();
                can_start_regex = false;
            }
            '}' => {
                if stack.pop() == Some(BraceFrame::TemplateExpr) {
                    in_template = true;
                } else {
                    can_start_regex = true;
                }
            }
            '=' | ',' | ';' | ':' | '!' | '&' | '|' | '?' | '+' | '-' | '*' | '%' | '^' | '~'
            | '<' | '>' | '/' => {
                can_start_regex = true;
            }
            _ => {
                can_start_regex = false;
            }
        }
        i += 1;
    }
    false
}

/// Builds a CSP-safe isolated-world read-only DOM Proxy evaluation script (ZERO `new Function` /
/// ZERO `eval`).
pub fn build_readonly_proxy_eval_js(expression: &str) -> Result<String, BotBrowserError> {
    validate_readonly_eval_expression(expression)?;
    let trimmed = expression.trim();
    // Support both single expressions (e.g. `document.title`, IIFEs) and multiline statement blocks
    // (e.g. `const rows = ...;\nreturn rows.length;`) without relying on `new Function`.
    let body = if is_top_level_statement_block(trimmed) {
        trimmed.to_string()
    } else {
        format!("return (\n{trimmed}\n);")
    };

    let template = r####"(() => {
  try {
    const _realDoc = document;
    const _realWin = window;
    const _realObject = Object;
    const _realReflect = Reflect;
    const BLOCKED_PROPS = new Set([
      "cookie", "localStorage", "sessionStorage", "indexedDB", "credentials",
      "clipboard", "serviceWorker", "caches", "cookieStore", "fetch",
      "XMLHttpRequest", "WebSocket", "EventSource", "Function", "eval",
      "importScripts", "open", "close", "write", "writeln", "execCommand",
      "alert", "confirm", "prompt", "postMessage", "opener", "top", "parent",
      "frames", "history", "sendBeacon", "setTimeout", "setInterval",
      "constructor", "__proto__", "prototype",
      "__fabushiSnapshot", "__fabushiObserver", "__fabushiLastResolved"
    ]);
    const BLOCKED_METHODS = new Set([
      "appendChild", "removeChild", "insertBefore", "replaceChild", "remove",
      "replaceWith", "after", "before", "prepend", "append", "click", "submit",
      "requestSubmit", "reset", "focus", "blur", "select", "dispatchEvent",
      "setAttribute", "setAttributeNS", "removeAttribute", "removeAttributeNS",
      "toggleAttribute", "addEventListener", "removeEventListener",
      "attachShadow", "scrollIntoView", "scrollTo", "scrollBy", "setRangeText"
    ]);
    const SENSITIVE_RE = /password|passwd|passcode|totp|one-time-code|secret|api_?key|auth_token|access_token|credit[-_ ]?card|card[-_ ]?number|cc-(?:number|csc|exp)|\b(?:otp|pin|pwd|token|cvv|cvc)\b/i;

    function isSensitiveElement(el) {
      if (!el || el.nodeType !== 1) return false;
      try {
        const tp = String((el.getAttribute && el.getAttribute("type")) || el.type || "").toLowerCase();
        if (tp === "password") return true;
        const hay = [
          el.getAttribute && el.getAttribute("autocomplete"),
          el.getAttribute && el.getAttribute("name"),
          el.getAttribute && el.getAttribute("id"),
          el.getAttribute && el.getAttribute("aria-label"),
          el.getAttribute && el.getAttribute("placeholder"),
          el.getAttribute && el.getAttribute("data-testid")
        ].filter(Boolean).join(" ");
        return SENSITIVE_RE.test(hay);
      } catch (_) {
        return true;
      }
    }

    const proxyCache = new WeakMap();
    const proxyToRaw = new WeakMap();
    function unwrapRaw(val) {
      if (val && (typeof val === "object" || typeof val === "function") && proxyToRaw.has(val)) {
        return proxyToRaw.get(val);
      }
      return val;
    }

    function wrapReadOnly(target) {
      if (target === null || target === undefined) return target;
      const t = typeof target;
      if (t !== "object" && t !== "function") return target;
      if (proxyToRaw.has(target)) return target;
      if (proxyCache.has(target)) return proxyCache.get(target);
      if (Array.isArray(target)) {
        return target.map((item) => wrapReadOnly(item));
      }
      const proxy = new Proxy(target, {
        get(obj, prop) {
          if (typeof prop === "string") {
            if (BLOCKED_PROPS.has(prop)) {
              throw new TypeError("read-only DOM proxy blocked access to '" + prop + "'");
            }
            if (BLOCKED_METHODS.has(prop)) {
              return () => {
                throw new TypeError("read-only DOM proxy blocked mutating method '" + prop + "'");
              };
            }
            if (isSensitiveElement(obj) && (prop === "value" || prop === "defaultValue" || prop === "textContent" || prop === "innerText")) {
              return "[REDACTED]";
            }
            if (prop === "getAttribute" && typeof obj.getAttribute === "function") {
              return (attrName) => {
                if (isSensitiveElement(obj) && String(attrName || "").toLowerCase() === "value") {
                  return "[REDACTED]";
                }
                return obj.getAttribute(attrName);
              };
            }
            if (prop === "style" || prop === "classList" || prop === "dataset") {
              const nested = _realReflect.get(obj, prop, obj);
              return wrapReadOnly(nested);
            }
            if (prop === "ownerDocument") return safeDocument;
            if (prop === "defaultView") return safeWindow;
          }
          const val = _realReflect.get(obj, prop, obj);
          if (typeof val === "function") {
            return function (...args) {
              const unwrappedArgs = args.map(unwrapRaw);
              const out = val.apply(obj, unwrappedArgs);
              if (out && typeof out === "object") {
                if (typeof out[Symbol.iterator] === "function" && !(out instanceof String)) {
                  try {
                    return Array.from(out, (item) => wrapReadOnly(item));
                  } catch (_) {
                    return wrapReadOnly(out);
                  }
                }
                return wrapReadOnly(out);
              }
              return out;
            };
          }
          return wrapReadOnly(val);
        },
        getPrototypeOf() {
          return null;
        },
        set(_obj, prop) {
          throw new TypeError("read-only DOM proxy blocked mutation of '" + String(prop) + "'");
        },
        defineProperty(_obj, prop) {
          throw new TypeError("read-only DOM proxy blocked defineProperty on '" + String(prop) + "'");
        },
        deleteProperty(_obj, prop) {
          throw new TypeError("read-only DOM proxy blocked delete on '" + String(prop) + "'");
        },
        setPrototypeOf() {
          throw new TypeError("read-only DOM proxy blocked setPrototypeOf");
        }
      });
      proxyCache.set(target, proxy);
      proxyToRaw.set(proxy, target);
      return proxy;
    }

    const safeGetComputedStyle = (el, pseudoElt) => {
      const rawEl = unwrapRaw(el);
      if (!rawEl || rawEl.nodeType !== 1) return null;
      try {
        return wrapReadOnly(_realWin.getComputedStyle(rawEl, pseudoElt));
      } catch (_) {
        return null;
      }
    };

    const safeLocation = _realObject.freeze({
      href: String(_realWin.location && _realWin.location.href || ""),
      origin: String(_realWin.location && _realWin.location.origin || ""),
      protocol: String(_realWin.location && _realWin.location.protocol || ""),
      host: String(_realWin.location && _realWin.location.host || ""),
      hostname: String(_realWin.location && _realWin.location.hostname || ""),
      port: String(_realWin.location && _realWin.location.port || ""),
      pathname: String(_realWin.location && _realWin.location.pathname || ""),
      search: String(_realWin.location && _realWin.location.search || ""),
      hash: String(_realWin.location && _realWin.location.hash || "")
    });
    const safeDocument = wrapReadOnly(_realDoc);
    const safeWindow = new Proxy({}, {
      get(_t, prop) {
        if (prop === "document") return safeDocument;
        if (prop === "location") return safeLocation;
        if (prop === "innerWidth") return Number(_realWin.innerWidth || 0);
        if (prop === "innerHeight") return Number(_realWin.innerHeight || 0);
        if (prop === "scrollX" || prop === "pageXOffset") return Number(_realWin.scrollX || 0);
        if (prop === "scrollY" || prop === "pageYOffset") return Number(_realWin.scrollY || 0);
        if (prop === "devicePixelRatio") return Number(_realWin.devicePixelRatio || 1);
        if (prop === "getComputedStyle") return safeGetComputedStyle;
        if (typeof prop === "string" && BLOCKED_PROPS.has(prop)) {
          throw new TypeError("read-only DOM proxy blocked access to window." + prop);
        }
        return undefined;
      },
      getPrototypeOf() {
        return null;
      },
      set(_t, prop) {
        throw new TypeError("read-only DOM proxy blocked mutation of window." + String(prop));
      }
    });

    const blockedApi = (name) => () => {
      throw new TypeError("read-only DOM sandbox blocked " + name);
    };

    const safeObject = _realObject.freeze({
      keys: (o) => _realObject.keys(o),
      values: (o) => _realObject.values(o),
      entries: (o) => _realObject.entries(o),
      fromEntries: (it) => _realObject.fromEntries(it),
      is: (a, b) => _realObject.is(a, b),
      hasOwn: (o, k) => _realObject.prototype.hasOwnProperty.call(o, k),
      assign: (target, ...sources) => {
        if (proxyToRaw.has(target)) {
          throw new TypeError("read-only DOM sandbox blocked Object.assign on DOM proxy");
        }
        return _realObject.assign(target, ...sources);
      },
      freeze: (o) => proxyToRaw.has(o) ? o : _realObject.freeze(o),
      create: (proto) => {
        if (proto !== null) {
          throw new TypeError("read-only DOM sandbox only allows Object.create(null)");
        }
        return _realObject.create(null);
      },
      getPrototypeOf: blockedApi("Object.getPrototypeOf"),
      setPrototypeOf: blockedApi("Object.setPrototypeOf"),
      defineProperty: blockedApi("Object.defineProperty"),
      defineProperties: blockedApi("Object.defineProperties"),
      getOwnPropertyDescriptor: blockedApi("Object.getOwnPropertyDescriptor"),
      getOwnPropertyDescriptors: blockedApi("Object.getOwnPropertyDescriptors")
    });

    const safeReflect = _realObject.freeze({
      get: (target, prop, receiver) => {
        if (typeof prop === "string" && BLOCKED_PROPS.has(prop)) {
          throw new TypeError("read-only DOM sandbox blocked Reflect.get('" + prop + "')");
        }
        return _realReflect.get(target, prop, receiver);
      },
      has: (target, prop) => _realReflect.has(target, prop),
      ownKeys: (target) => _realReflect.ownKeys(target),
      getPrototypeOf: blockedApi("Reflect.getPrototypeOf"),
      setPrototypeOf: blockedApi("Reflect.setPrototypeOf"),
      defineProperty: blockedApi("Reflect.defineProperty"),
      construct: blockedApi("Reflect.construct"),
      apply: blockedApi("Reflect.apply")
    });

    const _evalFn = (
      document, window, globalThis, self, location, getComputedStyle, Object, Reflect,
      fetch, XMLHttpRequest, WebSocket, EventSource,
      localStorage, sessionStorage, indexedDB, caches, cookieStore,
      navigator, history, Function, importScripts, open,
      alert, confirm, prompt, setTimeout, setInterval, postMessage, top, parent, frames
    ) => {
      "use strict";
      __USER_BODY__
    };

    const rawResult = _evalFn(
      safeDocument, safeWindow, safeWindow, safeWindow, safeLocation, safeGetComputedStyle, safeObject, safeReflect,
      blockedApi("fetch"), blockedApi("XMLHttpRequest"), blockedApi("WebSocket"), blockedApi("EventSource"),
      undefined, undefined, undefined, undefined, undefined,
      _realObject.freeze({ language: String(_realWin.navigator && _realWin.navigator.language || "") }),
      undefined, blockedApi("Function"), blockedApi("importScripts"), blockedApi("open"),
      blockedApi("alert"), blockedApi("confirm"), blockedApi("prompt"),
      blockedApi("setTimeout"), blockedApi("setInterval"), blockedApi("postMessage"),
      safeWindow, safeWindow, _realObject.freeze([])
    );

    const safeOut = rawResult === undefined ? null : rawResult;
    return JSON.stringify({ ok: true, value: safeOut });
  } catch (err) {
    const errMsg = String((err && err.message) ? err.message : err);
    const isBlocked = errMsg.indexOf("read-only DOM ") === 0;
    return JSON.stringify({
      ok: false,
      blocked: isBlocked,
      error: errMsg
    });
  }
})()"####;

    Ok(template.replace("__USER_BODY__", &body))
}

fn redact_secret_tokens_in_str(input: &str) -> (String, usize) {
    let mut redactions = 0usize;
    let mut out = String::with_capacity(input.len());
    let mut first = true;

    // Preserve exact text if no sensitive token prefixes appear to avoid altering formatting.
    let lower = input.to_ascii_lowercase();
    let has_url_with_params = (lower.contains("http://") || lower.contains("https://"))
        && (lower.contains('?') || lower.contains('#') || lower.contains('@'));
    let might_have_secret = has_url_with_params
        || lower.contains("bearer")
        || lower.contains("sk-")
        || lower.contains("ghp_")
        || lower.contains("gho_")
        || lower.contains("ghu_")
        || lower.contains("ghs_")
        || lower.contains("ghr_")
        || lower.contains("akia")
        || lower.contains("eyj")
        || lower.contains("password=")
        || lower.contains("access_token=")
        || lower.contains("refresh_token=")
        || lower.contains("api_key=")
        || lower.contains("token=");
    if !might_have_secret {
        return (input.to_string(), 0);
    }

    let mut prev_was_bearer = false;
    for tok in input.split_whitespace() {
        if !first {
            out.push(' ');
        }
        first = false;
        let t_low = tok.to_ascii_lowercase();
        let is_jwt = tok.starts_with("eyJ")
            && tok.len() >= 32
            && tok.matches('.').count() == 2;
        let is_prefixed_key = (t_low.starts_with("sk-") && tok.len() >= 18)
            || (t_low.starts_with("ghp_") && tok.len() >= 20)
            || (t_low.starts_with("gho_") && tok.len() >= 20)
            || (t_low.starts_with("ghu_") && tok.len() >= 20)
            || (t_low.starts_with("ghs_") && tok.len() >= 20)
            || (t_low.starts_with("ghr_") && tok.len() >= 20)
            || (tok.starts_with("AKIA") && tok.len() >= 16);

        if prev_was_bearer && tok.len() >= 12 {
            out.push_str("[REDACTED]");
            redactions += 1;
            prev_was_bearer = false;
            continue;
        }
        prev_was_bearer = t_low == "bearer";

        if is_jwt || is_prefixed_key {
            out.push_str("[REDACTED]");
            redactions += 1;
        } else if t_low.starts_with("http://") || t_low.starts_with("https://") {
            let redacted_url = crate::host_facts::redact_sensitive_url(tok);
            if redacted_url != tok {
                redactions += 1;
            }
            out.push_str(&redacted_url);
        } else if t_low.contains("password=")
            || t_low.contains("access_token=")
            || t_low.contains("refresh_token=")
            || t_low.contains("api_key=")
            || t_low.contains("token=")
        {
            out.push_str("[REDACTED]");
            redactions += 1;
        } else {
            out.push_str(tok);
        }
    }
    (out, redactions)
}

fn redact_value_recursive(value: Value, redactions: &mut usize) -> Value {
    match value {
        Value::String(s) => {
            let (clean, count) = redact_secret_tokens_in_str(&s);
            *redactions += count;
            Value::String(clean)
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| redact_value_recursive(v, redactions))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                let k_low = k.to_ascii_lowercase();
                if matches!(
                    k_low.as_str(),
                    "password"
                        | "passwd"
                        | "secret"
                        | "token"
                        | "access_token"
                        | "refresh_token"
                        | "api_key"
                        | "apikey"
                        | "authorization"
                        | "cookie"
                ) {
                    *redactions += 1;
                    out.insert(k, Value::String("[REDACTED]".to_string()));
                } else {
                    out.insert(k, redact_value_recursive(v, redactions));
                }
            }
            Value::Object(out)
        }
        other => other,
    }
}

/// Redacts secrets from an evaluated JSON value and bounds serialized text to `max_bytes`.
pub fn sanitize_readonly_eval_value(value: Value, max_bytes: usize) -> ReadOnlyEvalResult {
    let cap = max_bytes.max(128);
    let mut redacted_count = 0usize;
    let sanitized = redact_value_recursive(value, &mut redacted_count);
    let serialized = match &sanitized {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| "null".to_string()),
    };
    if serialized.len() > cap {
        let mut end = cap;
        while end > 0 && !serialized.is_char_boundary(end) {
            end -= 1;
        }
        let truncated_text = format!("{}...[truncated]", &serialized[..end]);
        ReadOnlyEvalResult {
            value: Value::String(truncated_text.clone()),
            text: truncated_text,
            truncated: true,
            redacted_count,
        }
    } else {
        ReadOnlyEvalResult {
            value: sanitized,
            text: serialized,
            truncated: false,
            redacted_count,
        }
    }
}

#[derive(Deserialize)]
struct EvalEnvelope {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    blocked: bool,
    #[serde(default)]
    value: Value,
    #[serde(default)]
    error: Option<String>,
}

/// Parses the `{ ok, blocked, value, error }` envelope emitted by [`build_readonly_proxy_eval_js`]
/// and applies secret redaction and size capping.
pub fn parse_and_sanitize_readonly_eval(raw: Value) -> Result<ReadOnlyEvalResult, BotBrowserError> {
    let envelope_opt: Option<EvalEnvelope> = if let Some(s) = raw.as_str() {
        serde_json::from_str(s).ok()
    } else {
        serde_json::from_value(raw.clone()).ok()
    };

    match envelope_opt {
        Some(env) if env.ok => Ok(sanitize_readonly_eval_value(
            env.value,
            MAX_READONLY_EVAL_OUTPUT_BYTES,
        )),
        Some(env) => {
            let reason = env
                .error
                .unwrap_or_else(|| "blocked by read-only DOM sandbox".to_string());
            let is_sandbox_block = env.blocked
                || reason.starts_with("read-only DOM ")
                || reason.contains("blocked by read-only DOM sandbox");
            if is_sandbox_block {
                Err(BotBrowserError::PermissionDenied(format!(
                    "readonly evaluate rejected: {reason}"
                )))
            } else {
                Err(BotBrowserError::ScriptReplay(format!(
                    "readonly evaluate runtime error: {reason}"
                )))
            }
        }
        None => Ok(sanitize_readonly_eval_value(
            raw,
            MAX_READONLY_EVAL_OUTPUT_BYTES,
        )),
    }
}

/// Evaluates `expression` inside a read-only DOM Proxy in the backend's isolated world
/// (`eval_observer_js`), capping output size and redacting secrets.
pub async fn evaluate_readonly_isolated_on_backend(
    backend: &dyn BrowserSessionBackend,
    expression: &str,
) -> Result<ReadOnlyEvalResult, BotBrowserError> {
    let wrapped = build_readonly_proxy_eval_js(expression)?;
    let raw = backend.eval_observer_js(&wrapped).await?;
    parse_and_sanitize_readonly_eval(raw)
}
