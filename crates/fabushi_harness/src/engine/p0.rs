//! 3 AM P0 Observability, Secret Redaction & Fail-Fast Diagnostic Helpers.
//!
//! Shared across `fabushi_harness` (`engine`, `mcp`, `drivers`, `server_ops`, `gateway`)
//! and `gpui_telegram_server` so every structured log event and caller-facing error:
//! - Never leaks Bearer tokens, API keys, cookies, passwords, JWTs, or URL credentials.
//! - Bounds diagnostic snippets safely on UTF-8 boundaries.
//! - Reports exact actionable context (what failed, invalid field/value received, expected
//!   format/constraint, and concrete fix hint).

use serde_json::Value;

use crate::atomic_io::truncate_utf8_bytes;

const REDACTED: &str = "[REDACTED]";

const SENSITIVE_KV_KEYS: &[&str] = &[
    "access_token",
    "refresh_token",
    "id_token",
    "session_token",
    "client_secret",
    "private_key",
    "signing_key",
    "turn_secret",
    "api_key",
    "apikey",
    "x-api-key",
    "x-auth-token",
    "authorization",
    "proxy-authorization",
    "set-cookie",
    "cookie",
    "password",
    "passwd",
    "secret",
    "token",
];

const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "api_key",
    "apikey",
    "key",
    "secret",
    "client_secret",
    "password",
    "passwd",
    "pwd",
    "code",
    "auth",
    "sig",
    "signature",
    "session",
    "jwt",
];

const KNOWN_SECRET_PREFIXES: &[&str] = &[
    "sk-ant-",
    "sk-proj-",
    "sk-live-",
    "sk-test-",
    "sk-",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "whsec_",
    "AIza",
];

/// Returns the JSON type name for a [`Value`] so validation errors state the exact invalid type.
pub fn json_type_name(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Formats a consistent, caller-actionable fail-fast error message assuming callers never read docs.
pub fn format_actionable_error(
    what: &str,
    field: &str,
    received: &str,
    expected: &str,
    hint: &str,
) -> String {
    let safe_received = bounded_diag_snippet(received, 80);
    format!(
        "{what}: invalid `{field}` (received: {safe_received}; expected: {expected}). Fix: {hint}"
    )
}

/// Validates a caller-supplied identifier used in KV keys, filenames, or routing paths.
///
/// Rejects blank values, control characters / NUL bytes, KV/path delimiters (`:`, `/`, `\`, `..`),
/// whitespace inside the identifier, and values exceeding `max_len`.
pub fn validate_safe_identifier<'a>(
    field: &str,
    raw: &'a str,
    max_len: usize,
    hint: &str,
) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format_actionable_error(
            "validation failed",
            field,
            "<empty>",
            &format!("non-empty identifier (1..={max_len} chars, no whitespace/:/path separators)"),
            hint,
        ));
    }
    if trimmed.len() > max_len {
        return Err(format_actionable_error(
            "validation failed",
            field,
            &format!("{} bytes", trimmed.len()),
            &format!("at most {max_len} bytes"),
            hint,
        ));
    }
    if trimmed.contains("..")
        || trimmed.bytes().any(|b| {
            b <= 0x20 || b == 0x7f || matches!(b, b':' | b'/' | b'\\' | b'?' | b'#' | b'*')
        })
    {
        return Err(format_actionable_error(
            "validation failed",
            field,
            &format!("{trimmed:?}"),
            "identifier without whitespace, control bytes, '..', ':', '/', '\\', '?', '#', or '*'",
            hint,
        ));
    }
    Ok(trimmed)
}

/// Masks an email address (`alice@example.com` -> `a***@example.com`) for PII-safe P0 logging.
pub fn mask_email_for_log(email: &str) -> String {
    let trimmed = email.trim();
    let Some((local, domain)) = trimmed.split_once('@') else {
        return "[invalid-email]".to_string();
    };
    let mut chars = local.chars();
    let prefix = match chars.next() {
        Some(ch) => ch.to_string(),
        None => String::new(),
    };
    format!("{prefix}***@{domain}")
}

/// Redacts URL userinfo (`user:pass@`) and sensitive query parameters before logging or erroring.
pub fn redact_url_for_log(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(mut parsed) = url::Url::parse(trimmed) {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            let _ = parsed.set_username(REDACTED);
            let _ = parsed.set_password(None);
        }
        if parsed.query().is_some() {
            let pairs: Vec<(String, String)> = parsed
                .query_pairs()
                .map(|(k, v)| {
                    let key_lower = k.to_ascii_lowercase();
                    let sensitive = SENSITIVE_QUERY_KEYS
                        .iter()
                        .any(|s| key_lower == *s || key_lower.ends_with(s));
                    if sensitive {
                        (k.into_owned(), REDACTED.to_string())
                    } else {
                        (k.into_owned(), redact_sensitive_text(&v))
                    }
                })
                .collect();
            parsed.query_pairs_mut().clear().extend_pairs(pairs);
        }
        if let Some(frag) = parsed.fragment() {
            if !frag.is_empty() {
                parsed.set_fragment(Some(REDACTED));
            }
        }
        return parsed.to_string();
    }
    redact_sensitive_text(trimmed)
}

/// Redacts secrets (Bearer/Basic tokens, Cookies, API keys, passwords, JWTs, URL userinfo)
/// from arbitrary error strings, stderr tails, and log fields.
pub fn redact_sensitive_text(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let step1 = redact_url_userinfo_inline(raw);
    let step2 = redact_auth_schemes(&step1);
    let step3 = redact_sensitive_kv_pairs(&step2);
    redact_known_secret_tokens(&step3)
}

/// Redacts secrets, collapses newlines, and bounds output to `max_bytes` on UTF-8 char boundaries.
pub fn bounded_diag_snippet(raw: &str, max_bytes: usize) -> String {
    if max_bytes == 0 {
        return String::new();
    }
    let redacted = redact_sensitive_text(raw);
    let single_line = redacted
        .replace('\r', " ")
        .replace('\n', " ")
        .trim()
        .to_string();
    if single_line.len() <= max_bytes {
        single_line
    } else {
        let prefix = truncate_utf8_bytes(&single_line, max_bytes);
        format!("{prefix}...[truncated]")
    }
}

fn redact_url_userinfo_inline(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(scheme_pos) = rest.find("://") {
        let after_scheme = scheme_pos + 3;
        out.push_str(&rest[..after_scheme]);
        let tail = &rest[after_scheme..];
        let auth_end = tail
            .find(|c: char| matches!(c, '/' | '?' | '#' | ' ' | '\t' | '\r' | '\n' | '"' | '\''))
            .unwrap_or(tail.len());
        let authority = &tail[..auth_end];
        if let Some(at_pos) = authority.rfind('@') {
            out.push_str(REDACTED);
            out.push('@');
            out.push_str(&authority[at_pos + 1..]);
        } else {
            out.push_str(authority);
        }
        rest = &tail[auth_end..];
    }
    out.push_str(rest);
    out
}

fn redact_auth_schemes(input: &str) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let matched_len = if lower[i..].starts_with("bearer ") {
            Some(7)
        } else if lower[i..].starts_with("basic ") {
            Some(6)
        } else {
            None
        };
        if let Some(prefix_len) = matched_len {
            let boundary_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            if boundary_ok {
                out.push_str(&input[i..i + prefix_len]);
                let mut val_start = i + prefix_len;
                while val_start < bytes.len() && bytes[val_start] == b' ' {
                    out.push(' ');
                    val_start += 1;
                }
                let mut val_end = val_start;
                while val_end < bytes.len() && !is_token_terminator(bytes[val_end]) {
                    val_end += 1;
                }
                if val_end > val_start {
                    out.push_str(REDACTED);
                    i = val_end;
                } else {
                    i = val_start;
                }
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_sensitive_kv_pairs(input: &str) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let mut matched_key: Option<&'static str> = None;
        for key in SENSITIVE_KV_KEYS {
            if lower[i..].starts_with(key) {
                let prev_ok = i == 0
                    || !matches!(
                        bytes[i - 1],
                        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-'
                    );
                if prev_ok {
                    matched_key = Some(*key);
                    break;
                }
            }
        }
        if let Some(key) = matched_key {
            let mut sep = i + key.len();
            // Optional closing quote in JSON `"token": "..."`
            if sep < bytes.len() && matches!(bytes[sep], b'"' | b'\'') {
                sep += 1;
            }
            while sep < bytes.len() && matches!(bytes[sep], b' ' | b'\t') {
                sep += 1;
            }
            if sep < bytes.len() && matches!(bytes[sep], b'=' | b':') {
                let sep_char = bytes[sep];
                sep += 1;
                while sep < bytes.len() && matches!(bytes[sep], b' ' | b'\t') {
                    sep += 1;
                }
                out.push_str(&input[i..sep]);
                if sep < bytes.len() && matches!(bytes[sep], b'"' | b'\'') {
                    let quote = bytes[sep];
                    out.push(quote as char);
                    let mut val_end = sep + 1;
                    while val_end < bytes.len() && bytes[val_end] != quote {
                        if bytes[val_end] == b'\\' && val_end + 1 < bytes.len() {
                            let escaped_len = input[val_end + 1..]
                                .chars()
                                .next()
                                .map_or(1, char::len_utf8);
                            val_end += 1 + escaped_len;
                        } else {
                            let ch_len = input[val_end..]
                                .chars()
                                .next()
                                .map_or(1, char::len_utf8);
                            val_end += ch_len;
                        }
                    }
                    out.push_str(REDACTED);
                    if val_end < bytes.len() {
                        out.push(quote as char);
                        i = val_end + 1;
                    } else {
                        i = val_end;
                    }
                    continue;
                } else {
                    let is_header_line_secret = sep_char == b':'
                        && matches!(
                            key,
                            "cookie" | "set-cookie" | "authorization" | "proxy-authorization"
                        );
                    let mut val_end = sep;
                    while val_end < bytes.len() {
                        let b = bytes[val_end];
                        if is_header_line_secret {
                            if matches!(b, b'\r' | b'\n') {
                                break;
                            }
                        } else if is_kv_value_terminator(b) {
                            break;
                        }
                        val_end += 1;
                    }
                    if val_end > sep {
                        out.push_str(REDACTED);
                        i = val_end;
                    } else {
                        i = sep;
                    }
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_known_secret_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if prev_ok {
            // JWT pattern: eyJ<b64>.<b64>.<b64>
            if input[i..].starts_with("eyJ") {
                let mut end = i;
                while end < bytes.len() && !is_token_terminator(bytes[end]) {
                    end += 1;
                }
                let candidate = &input[i..end];
                if candidate.len() >= 20 && candidate.split('.').count() == 3 {
                    out.push_str(REDACTED);
                    i = end;
                    continue;
                }
            }
            let prefix_hit = KNOWN_SECRET_PREFIXES
                .iter()
                .find(|p| input[i..].starts_with(*p));
            if let Some(prefix) = prefix_hit {
                let mut end = i + prefix.len();
                while end < bytes.len() && !is_token_terminator(bytes[end]) {
                    end += 1;
                }
                // Only redact when there is actual secret material after the prefix.
                if end >= i + prefix.len() + 6 {
                    out.push_str(REDACTED);
                    i = end;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_token_terminator(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}' | b'&'
    )
}

fn is_kv_value_terminator(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'\r' | b'\n' | b',' | b';' | b'&' | b')' | b']' | b'}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_bearer_cookies_kv_jwts_prefixed_keys_and_urls() {
        let raw = "Authorization: Bearer super_secret_tok_12345\n\
                   Cookie: sid=abc999; csrf=second_cookie_secret\n\
                   {\"api_key\": \"sk-proj-1234567890abcdef\"}\n\
                   jwt=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.signature123456\n\
                   https://admin:hunter2@db.internal/app?token=raw_tok&ok=1\n\
                   phase=dispatch status=ok";
        let clean = redact_sensitive_text(raw);
        assert!(!clean.contains("super_secret_tok_12345"), "got: {clean}");
        assert!(!clean.contains("abc999"), "got: {clean}");
        assert!(!clean.contains("second_cookie_secret"), "got: {clean}");
        assert!(!clean.contains("sk-proj-1234567890abcdef"), "got: {clean}");
        assert!(!clean.contains("signature123456"), "got: {clean}");
        assert!(!clean.contains("hunter2"), "got: {clean}");
        assert!(!clean.contains("raw_tok"), "got: {clean}");
        assert!(clean.contains("phase=dispatch status=ok"), "got: {clean}");
        assert!(clean.contains("[REDACTED]"));
    }

    #[test]
    fn redact_url_for_log_strips_userinfo_and_sensitive_query_params() {
        let clean = redact_url_for_log(
            "https://alice:mysecret@example.com/ws?token=tok123&chat_id=42&api_key=k999#frag_tok",
        );
        assert!(!clean.contains("mysecret"), "got: {clean}");
        assert!(!clean.contains("tok123"), "got: {clean}");
        assert!(!clean.contains("k999"), "got: {clean}");
        assert!(!clean.contains("frag_tok"), "got: {clean}");
        assert!(clean.contains("chat_id=42"), "got: {clean}");
    }

    #[test]
    fn mask_email_handles_ascii_and_unicode_safely() {
        assert_eq!(mask_email_for_log("alice@example.com"), "a***@example.com");
        assert_eq!(mask_email_for_log("张伟@example.cn"), "张***@example.cn");
        assert_eq!(mask_email_for_log("not-an-email"), "[invalid-email]");
    }

    #[test]
    fn bounded_diag_snippet_redacts_before_truncation_on_utf8_boundary() {
        let raw = "err line1\nAuthorization: Bearer secret_token_xyz\n你好世界你好世界你好世界你好世界";
        let snip = bounded_diag_snippet(raw, 45);
        assert!(!snip.contains("secret_token_xyz"), "got: {snip}");
        assert!(snip.contains("[REDACTED]"), "got: {snip}");
        assert!(!snip.contains('\n'), "got: {snip}");
        assert!(snip.ends_with("...[truncated]"), "got: {snip}");
    }

    #[test]
    fn validate_safe_identifier_rejects_kv_and_path_injection() {
        assert_eq!(
            validate_safe_identifier("bot_id", "bot_alpha-1", 64, "use alphanumeric").unwrap(),
            "bot_alpha-1"
        );
        let err = validate_safe_identifier("bot_id", "foo:bar", 64, "use alphanumeric")
            .expect_err("must reject colon");
        assert!(err.contains("bot_id") && err.contains("Fix:"));
        assert!(validate_safe_identifier("bot_id", "../etc", 64, "use alphanumeric").is_err());
        assert!(validate_safe_identifier("bot_id", "   ", 64, "use alphanumeric").is_err());
    }

    #[test]
    fn redaction_handles_multibyte_utf8_and_backslash_escapes_without_panicking() {
        let raw = r#"{"secret":"abc\é🎉中文"} token=🔑秘密值 Bearer café_secret_99"#;
        let clean = redact_sensitive_text(raw);
        assert!(!clean.contains("中文"), "got: {clean}");
        assert!(!clean.contains("秘密值"), "got: {clean}");
        assert!(!clean.contains("café_secret_99"), "got: {clean}");
        assert!(clean.contains("[REDACTED]"));
    }

    #[test]
    fn redaction_never_duplicates_prefix_on_empty_auth_or_kv_values() {
        assert_eq!(redact_sensitive_text("Authorization: Bearer "), "Authorization: [REDACTED]");
        assert_eq!(redact_sensitive_text("Bearer "), "Bearer ");
        assert_eq!(redact_sensitive_text("Bearer \"\""), "Bearer \"\"");
        assert_eq!(redact_sensitive_text("token="), "token=");
        assert_eq!(redact_sensitive_text("token=, ok=1"), "token=, ok=1");
        assert_eq!(redact_sensitive_text("cookie:\nnext"), "cookie:\nnext");
    }
}
