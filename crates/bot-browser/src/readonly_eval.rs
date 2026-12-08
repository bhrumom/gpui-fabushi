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
    ("importscripts", "script loading via importScripts is prohibited"),
];

const BLOCKED_CALL_IDENTIFIERS: &[(&str, &str)] = &[
    ("fetch", "network requests via fetch() are prohibited"),
    ("eval", "dynamic evaluation via eval() is prohibited"),
    ("function", "dynamic compilation via Function() is prohibited"),
    ("import", "dynamic import() is prohibited"),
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

    check_balanced_js_delimiters(trimmed)?;
    Ok(())
}

fn contains_call_identifier(lower: &str, ident: &str) -> bool {
    let bytes = lower.as_bytes();
    let needle = ident.as_bytes();
    let mut pos = 0usize;
    while pos + needle.len() <= bytes.len() {
        if let Some(found) = lower[pos..].find(ident) {
            let start = pos + found;
            let end = start + needle.len();
            let before_ok = start == 0
                || !(bytes[start - 1].is_ascii_alphanumeric()
                    || bytes[start - 1] == b'_'
                    || bytes[start - 1] == b'$');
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

/// Ensures quotes, comments, parentheses, brackets, and braces are balanced so an expression
/// cannot break out of the shadowed read-only proxy IIFE wrapper.
fn check_balanced_js_delimiters(src: &str) -> Result<(), BotBrowserError> {
    let mut stack: Vec<char> = Vec::new();
    let mut chars = src.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    let mut in_template = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    let mut escaped = false;

    while let Some(ch) = chars.next() {
        if in_line_comment {
            if ch == '\n' {
                in_line_comment = false;
            }
            continue;
        }
        if in_block_comment {
            if ch == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_block_comment = false;
            }
            continue;
        }
        if in_single {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_template {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '`' {
                in_template = false;
            }
            continue;
        }

        match ch {
            '/' if chars.peek() == Some(&'/') => {
                chars.next();
                in_line_comment = true;
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                in_block_comment = true;
            }
            '\'' => in_single = true,
            '"' => in_double = true,
            '`' => in_template = true,
            '(' | '[' | '{' => stack.push(ch),
            ')' => {
                if stack.pop() != Some('(') {
                    return Err(BotBrowserError::PermissionDenied(
                        "readonly evaluate expression has unbalanced ')'".to_string(),
                    ));
                }
            }
            ']' => {
                if stack.pop() != Some('[') {
                    return Err(BotBrowserError::PermissionDenied(
                        "readonly evaluate expression has unbalanced ']'".to_string(),
                    ));
                }
            }
            '}' => {
                if stack.pop() != Some('{') {
                    return Err(BotBrowserError::PermissionDenied(
                        "readonly evaluate expression has unbalanced '}'".to_string(),
                    ));
                }
            }
            _ => {}
        }
    }

    if in_single || in_double || in_template || in_block_comment || !stack.is_empty() {
        return Err(BotBrowserError::PermissionDenied(
            "readonly evaluate expression has unterminated string, comment, or delimiter"
                .to_string(),
        ));
    }
    Ok(())
}

/// Builds a CSP-safe isolated-world read-only DOM Proxy evaluation script (ZERO `new Function` /
/// ZERO `eval`).
pub fn build_readonly_proxy_eval_js(expression: &str) -> Result<String, BotBrowserError> {
    validate_readonly_eval_expression(expression)?;
    let trimmed = expression.trim();
    // Support both single expressions (e.g. `document.title`) and explicit statement blocks that
    // use `return ...` without relying on `new Function`.
    let body = if trimmed.starts_with("return ") || trimmed.contains("; return ") {
        trimmed.to_string()
    } else {
        format!("return (\n{trimmed}\n);")
    };

    let template = r####"(() => {
  try {
    const _realDoc = document;
    const _realWin = window;
    const BLOCKED_PROPS = new Set([
      "cookie", "localStorage", "sessionStorage", "indexedDB", "credentials",
      "clipboard", "serviceWorker", "caches", "cookieStore", "fetch",
      "XMLHttpRequest", "WebSocket", "EventSource", "Function", "eval",
      "importScripts", "open", "close", "write", "writeln", "execCommand",
      "alert", "confirm", "prompt", "postMessage", "opener", "top", "parent",
      "frames", "history", "sendBeacon", "setTimeout", "setInterval",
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
    function wrapReadOnly(target) {
      if (target === null || target === undefined) return target;
      const t = typeof target;
      if (t !== "object" && t !== "function") return target;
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
              const nested = Reflect.get(obj, prop, obj);
              return wrapReadOnly(nested);
            }
            if (prop === "ownerDocument") return safeDocument;
            if (prop === "defaultView") return safeWindow;
          }
          const val = Reflect.get(obj, prop, obj);
          if (typeof val === "function") {
            return function (...args) {
              const out = val.apply(obj, args);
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
      return proxy;
    }

    const safeLocation = Object.freeze({
      href: String(_realWin.location && _realWin.location.href || ""),
      origin: String(_realWin.location && _realWin.location.origin || ""),
      protocol: String(_realWin.location && _realWin.location.protocol || ""),
      host: String(_realWin.location && _realWin.location.host || ""),
      hostname: String(_realWin.location && _realWin.location.hostname || ""),
      pathname: String(_realWin.location && _realWin.location.pathname || ""),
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
        if (prop === "getComputedStyle") {
          return (el) => {
            try { return wrapReadOnly(_realWin.getComputedStyle(el)); } catch (_) { return null; }
          };
        }
        if (typeof prop === "string" && BLOCKED_PROPS.has(prop)) {
          throw new TypeError("read-only DOM proxy blocked access to window." + prop);
        }
        return undefined;
      },
      set(_t, prop) {
        throw new TypeError("read-only DOM proxy blocked mutation of window." + String(prop));
      }
    });

    const blockedApi = (name) => () => {
      throw new TypeError("read-only DOM sandbox blocked " + name);
    };

    const _evalFn = (
      document, window, globalThis, self, location,
      fetch, XMLHttpRequest, WebSocket, EventSource,
      localStorage, sessionStorage, indexedDB, caches, cookieStore,
      navigator, history, Function, importScripts, open,
      alert, confirm, prompt, setTimeout, setInterval, postMessage, top, parent, frames
    ) => {
      "use strict";
      __USER_BODY__
    };

    const rawResult = _evalFn(
      safeDocument, safeWindow, safeWindow, safeWindow, safeLocation,
      blockedApi("fetch"), blockedApi("XMLHttpRequest"), blockedApi("WebSocket"), blockedApi("EventSource"),
      undefined, undefined, undefined, undefined, undefined,
      Object.freeze({ language: String(_realWin.navigator && _realWin.navigator.language || "") }),
      undefined, blockedApi("Function"), blockedApi("importScripts"), blockedApi("open"),
      blockedApi("alert"), blockedApi("confirm"), blockedApi("prompt"),
      blockedApi("setTimeout"), blockedApi("setInterval"), blockedApi("postMessage"),
      safeWindow, safeWindow, Object.freeze([])
    );

    const safeOut = rawResult === undefined ? null : rawResult;
    return JSON.stringify({ ok: true, value: safeOut });
  } catch (err) {
    return JSON.stringify({
      ok: false,
      error: String((err && err.message) ? err.message : err)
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
    value: Value,
    #[serde(default)]
    error: Option<String>,
}

/// Parses the `{ ok, value, error }` envelope emitted by [`build_readonly_proxy_eval_js`] and
/// applies secret redaction and size capping.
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
        Some(env) => Err(BotBrowserError::PermissionDenied(format!(
            "readonly evaluate rejected: {}",
            env.error
                .unwrap_or_else(|| "blocked by read-only DOM sandbox".to_string())
        ))),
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
