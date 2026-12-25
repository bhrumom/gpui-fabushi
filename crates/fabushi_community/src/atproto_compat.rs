//! Pure-Rust ATProto / Bluesky compatibility helpers for community identity, mentions,
//! bot anti-loop thread keys, and deterministic RecordKey normalization.
//!
//! Zero async, network, SQLite, or Tantivy dependencies — safe under default features.

use sha2::{Digest, Sha256};
use std::collections::HashSet;

/// Maximum byte length of a derived ATProto handle DNS label (leaves ample room for domain suffix).
pub const MAX_ATPROTO_HANDLE_LABEL_BYTES: usize = 48;

/// Maximum byte length of a valid ATProto `RecordKey`.
pub const MAX_ATPROTO_RKEY_BYTES: usize = 512;

/// Deterministically maps a legacy community handle (`[a-z0-9_]`, arbitrary user input) into a valid
/// ATProto DNS label (`[a-z0-9-]`, 1..=48 ASCII bytes, starting and ending with an ASCII alphanumeric,
/// with no consecutive `--`). Falls back to `"actor-{id}"` if the sanitized label is empty.
pub fn derive_atproto_handle_label(raw_handle: &str, fallback_id: i64) -> String {
    let trimmed = raw_handle.trim().trim_start_matches('@');
    let mut out = String::with_capacity(trimmed.len().min(MAX_ATPROTO_HANDLE_LABEL_BYTES));
    let mut prev_dash = false;

    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if ch == '_' || ch == '-' {
            if !out.is_empty() && !prev_dash {
                out.push('-');
                prev_dash = true;
            }
        }
    }

    if out.len() > MAX_ATPROTO_HANDLE_LABEL_BYTES {
        out.truncate(MAX_ATPROTO_HANDLE_LABEL_BYTES);
    }

    let cleaned = out.trim_matches('-');
    if cleaned.is_empty() || !cleaned.as_bytes()[0].is_ascii_alphanumeric() {
        return format!("actor-{}", fallback_id.unsigned_abs());
    }
    cleaned.to_string()
}

/// Normalizes a `.domain` / `domain` suffix and combines it with `label` into a lowercase
/// `<label>.<domain>` ATProto handle.
pub fn format_atproto_handle(label: &str, domain_suffix: &str) -> String {
    let clean_label = normalize_label_segments(label);
    let clean_domain = normalize_domain_suffix(domain_suffix);
    if clean_domain.is_empty() {
        clean_label
    } else {
        format!("{clean_label}.{clean_domain}")
    }
}

fn normalize_label_segments(raw_label: &str) -> String {
    let trimmed = raw_label.trim().trim_start_matches('@').trim_matches('.');
    let mut segments = Vec::new();
    for seg in trimmed.split('.') {
        let mut out = String::with_capacity(seg.len().min(63));
        let mut prev_dash = false;
        for ch in seg.chars() {
            if ch.is_ascii_alphanumeric() {
                out.push(ch.to_ascii_lowercase());
                prev_dash = false;
            } else if (ch == '_' || ch == '-') && !out.is_empty() && !prev_dash {
                out.push('-');
                prev_dash = true;
            }
        }
        if out.len() > 63 {
            out.truncate(63);
        }
        let cleaned = out.trim_matches('-');
        if !cleaned.is_empty() {
            segments.push(cleaned.to_string());
        }
    }
    if segments.is_empty() {
        "actor".to_string()
    } else {
        segments.join(".")
    }
}

fn normalize_domain_suffix(domain_suffix: &str) -> String {
    let mut s = domain_suffix.trim();
    if let Some(rest) = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")) {
        s = rest;
    }
    if let Some((host_port, _)) = s.split_once('/') {
        s = host_port;
    }
    if let Some((host, _)) = s.split_once(':') {
        s = host;
    }
    s.trim_matches('.').to_ascii_lowercase()
}

#[inline]
fn is_valid_mention_prev(prev: Option<char>) -> bool {
    prev.is_none_or(|c| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '.' | '-' | '$' | '@' | '+'))
}

fn is_valid_atproto_domain_handle(candidate: &str) -> bool {
    if candidate.is_empty() || candidate.len() > 253 || !candidate.is_ascii() {
        return false;
    }
    let labels: Vec<&str> = candidate.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    let last_idx = labels.len() - 1;
    for (idx, label) in labels.iter().enumerate() {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return false;
        }
        if !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-') {
            return false;
        }
        if idx == last_idx && !bytes[0].is_ascii_alphabetic() {
            return false;
        }
    }
    true
}

fn is_valid_legacy_handle(candidate: &str) -> bool {
    let bytes = candidate.as_bytes();
    if bytes.len() < 2 || bytes.len() > 32 {
        return false;
    }
    if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    let mut has_alnum = false;
    for &b in bytes {
        if b.is_ascii_alphanumeric() {
            has_alnum = true;
        } else if b != b'_' && b != b'-' {
            return false;
        }
    }
    has_alnum
}

/// Extracts all `@handle` mentions (both legacy `alice_bot` and ATProto domain handles like
/// `alice-bot.connect.ombhrum.com`) with exact UTF-8 byte spans `(byte_start, byte_end, handle)`.
///
/// `byte_start..byte_end` slices the full `"@handle"` token in `text`, while the returned `String`
/// is the normalized lowercase handle without the leading `'@'`. Email addresses such as
/// `foo@bar.com` are ignored.
pub fn extract_atproto_mention_spans(text: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut pos = 0usize;

    while pos < text.len() {
        let rest = &text[pos..];
        let Some(ch) = rest.chars().next() else {
            break;
        };

        if ch == '@' {
            let prev = text[..pos].chars().next_back();
            if is_valid_mention_prev(prev) {
                let after_at = &rest[1..];
                let raw_end = after_at
                    .char_indices()
                    .find(|(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
                    .map_or(after_at.len(), |(idx, _)| idx);

                let candidate = after_at[..raw_end].trim_end_matches(['.', '-']);
                let valid = if candidate.contains('.') {
                    is_valid_atproto_domain_handle(candidate)
                } else {
                    is_valid_legacy_handle(candidate)
                };

                if valid {
                    let byte_end = pos + 1 + candidate.len();
                    out.push((pos, byte_end, candidate.to_ascii_lowercase()));
                    pos = byte_end;
                    continue;
                }
            }
        }

        pos += ch.len_utf8();
    }

    out
}

/// Extracts unique lowercase `@handle` mentions (both legacy `alice_bot` and ATProto domain handles)
/// in first-seen order, ignoring email addresses such as `foo@bar.com`.
pub fn extract_atproto_mention_handles(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut handles = Vec::new();
    for (_, _, handle) in extract_atproto_mention_spans(text) {
        if seen.insert(handle.clone()) {
            handles.push(handle);
        }
    }
    handles
}

fn normalize_at_uri_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !trimmed
        .as_bytes()
        .get(..5)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"at://"))
    {
        return None;
    }
    let body = trimmed[5..].trim_end_matches('/');
    if body.is_empty() {
        return None;
    }
    let (auth, rest) = match body.split_once('/') {
        Some((a, r)) => (a, Some(r)),
        None => (body, None),
    };
    if auth.is_empty() {
        return None;
    }
    let norm_auth = if auth
        .as_bytes()
        .get(..4)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"did:"))
    {
        let mut parts = auth.splitn(3, ':');
        match (parts.next(), parts.next(), parts.next()) {
            (Some(_), Some(method), Some(id)) if !method.is_empty() && !id.is_empty() => {
                format!("did:{}:{id}", method.to_ascii_lowercase())
            }
            _ => auth.to_string(),
        }
    } else {
        auth.to_ascii_lowercase()
    };
    match rest {
        Some(r) if !r.is_empty() => Some(format!("at://{norm_auth}/{r}")),
        _ => Some(format!("at://{norm_auth}")),
    }
}

/// Normalizes a canonical `BotLoopGuard` thread key across XRPC AT-URIs and legacy REST/Bot API
/// post IDs so 5-hop anti-loop counting is unified across all entrypoints.
pub fn canonical_bot_thread_key(root_at_uri: Option<&str>, legacy_post_id: Option<&str>) -> String {
    if let Some(uri) = root_at_uri.map(str::trim).filter(|s| !s.is_empty()) {
        return normalize_at_uri_key(uri).unwrap_or_else(|| uri.to_string());
    }
    if let Some(post_id) = legacy_post_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(at_key) = normalize_at_uri_key(post_id) {
            return at_key;
        }
        return format!("post:{post_id}");
    }
    "thread:unknown".to_string()
}

#[inline]
fn is_valid_rkey_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'~' | b'-')
}

/// Deterministically maps an arbitrary legacy ID (such as a `creation_id`) into a valid ATProto
/// `RecordKey` (`[A-Za-z0-9._:~-]`, 1..=512 ASCII bytes, never `"."` or `".."`).
pub fn normalize_atproto_rkey_from_id(raw_id: &str) -> String {
    let trimmed = raw_id.trim();
    if !trimmed.is_empty()
        && trimmed.len() <= MAX_ATPROTO_RKEY_BYTES
        && trimmed != "."
        && trimmed != ".."
        && trimmed.bytes().all(is_valid_rkey_byte)
    {
        return trimmed.to_string();
    }

    let digest = Sha256::digest(raw_id.as_bytes());
    let mut suffix = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut suffix, "{byte:02x}");
    }

    const MAX_PREFIX_BYTES: usize = MAX_ATPROTO_RKEY_BYTES - 1 - 16;
    let mut prefix = String::with_capacity(trimmed.len().min(MAX_PREFIX_BYTES));
    let mut prev_dash = false;
    for ch in trimmed.chars() {
        if ch.is_ascii() && is_valid_rkey_byte(ch as u8) {
            let b = ch as u8;
            if b == b'-' {
                if !prefix.is_empty() && !prev_dash {
                    prefix.push('-');
                    prev_dash = true;
                }
            } else {
                prefix.push(ch);
                prev_dash = false;
            }
        } else if !prefix.is_empty() && !prev_dash {
            prefix.push('-');
            prev_dash = true;
        }
        if prefix.len() >= MAX_PREFIX_BYTES {
            break;
        }
    }

    let clean_prefix = prefix.trim_matches(|c| c == '-' || c == '.');
    if clean_prefix.is_empty() {
        format!("id-{suffix}")
    } else {
        format!("{clean_prefix}-{suffix}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_valid_dns_label(label: &str) {
        assert!(!label.is_empty(), "label must not be empty");
        assert!(
            label.len() <= MAX_ATPROTO_HANDLE_LABEL_BYTES,
            "label '{}' exceeds {} bytes",
            label,
            MAX_ATPROTO_HANDLE_LABEL_BYTES
        );
        let bytes = label.as_bytes();
        assert!(
            bytes[0].is_ascii_alphanumeric(),
            "label '{}' must start with ASCII alphanumeric",
            label
        );
        assert!(
            bytes[bytes.len() - 1].is_ascii_alphanumeric(),
            "label '{}' must end with ASCII alphanumeric",
            label
        );
        assert!(
            bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-'),
            "label '{}' contains invalid chars",
            label
        );
        assert!(
            !label.contains("--"),
            "label '{}' must not contain consecutive dashes",
            label
        );
    }

    fn assert_valid_rkey(rkey: &str) {
        assert!(!rkey.is_empty(), "rkey must not be empty");
        assert!(
            rkey.len() <= MAX_ATPROTO_RKEY_BYTES,
            "rkey len {} exceeds {}",
            rkey.len(),
            MAX_ATPROTO_RKEY_BYTES
        );
        assert_ne!(rkey, ".");
        assert_ne!(rkey, "..");
        assert!(
            rkey.bytes().all(is_valid_rkey_byte),
            "rkey '{}' has invalid bytes",
            rkey
        );
    }

    #[test]
    fn derive_atproto_handle_label_normalizes_and_falls_back() {
        assert_eq!(derive_atproto_handle_label("Alice_Bot", 1), "alice-bot");
        assert_eq!(derive_atproto_handle_label("  @__Rust__Bot_42__ ", 7), "rust-bot-42");
        assert_eq!(derive_atproto_handle_label("123_bot", 9), "123-bot");
        assert_eq!(derive_atproto_handle_label("___---___", 42), "actor-42");
        assert_eq!(derive_atproto_handle_label("中文机器人", -77), "actor-77");
        assert_eq!(
            derive_atproto_handle_label("", i64::MIN),
            format!("actor-{}", i64::MIN.unsigned_abs())
        );

        let long_with_dash = format!("{}_suffix", "a".repeat(47));
        let derived = derive_atproto_handle_label(&long_with_dash, 3);
        assert_eq!(derived.len(), 47);
        assert_valid_dns_label(&derived);

        for sample in [
            "Alice_Bot",
            "---lead_trail---",
            "a__b--c_-d",
            "!!!",
            &"z".repeat(80),
            "@Mixed.Case!Bot",
        ] {
            let lbl = derive_atproto_handle_label(sample, 100);
            assert_valid_dns_label(&lbl);
        }
    }

    #[test]
    fn format_atproto_handle_normalizes_domain_suffix_and_case() {
        assert_eq!(
            format_atproto_handle("Alice_Bot", ".Connect.Ombhrum.Com"),
            "alice-bot.connect.ombhrum.com"
        );
        assert_eq!(
            format_atproto_handle("rust-helper", "connect.ombhrum.com"),
            "rust-helper.connect.ombhrum.com"
        );
        assert_eq!(
            format_atproto_handle(" @Bob-1 ", "https://Connect.Ombhrum.Com:443/"),
            "bob-1.connect.ombhrum.com"
        );
        assert_eq!(format_atproto_handle("alice", ""), "alice");
    }

    #[test]
    fn extract_atproto_mentions_handles_legacy_domain_unicode_and_ignores_emails() {
        let text = "Email foo@bar.com or a+b@example.org! Hi @Alice_Bot, 👋 @rust-bot.connect.ombhrum.com. 你好@Alice_Bot 和 (@Creator.Bsky.Social) @@bad @123.456 @___ @a";
        let spans = extract_atproto_mention_spans(text);
        assert_eq!(spans.len(), 4);

        assert_eq!(&text[spans[0].0..spans[0].1], "@Alice_Bot");
        assert_eq!(spans[0].2, "alice_bot");

        assert_eq!(
            &text[spans[1].0..spans[1].1],
            "@rust-bot.connect.ombhrum.com"
        );
        assert_eq!(spans[1].2, "rust-bot.connect.ombhrum.com");

        assert_eq!(&text[spans[2].0..spans[2].1], "@Alice_Bot");
        assert_eq!(spans[2].2, "alice_bot");

        assert_eq!(&text[spans[3].0..spans[3].1], "@Creator.Bsky.Social");
        assert_eq!(spans[3].2, "creator.bsky.social");

        let unique = extract_atproto_mention_handles(text);
        assert_eq!(
            unique,
            vec![
                "alice_bot".to_string(),
                "rust-bot.connect.ombhrum.com".to_string(),
                "creator.bsky.social".to_string(),
            ]
        );
    }

    #[test]
    fn canonical_bot_thread_key_unifies_xrpc_and_legacy_ids() {
        let uri_key = canonical_bot_thread_key(
            Some("AT://DID:PLC:abc123/app.bsky.feed.post/3k2xyz/"),
            Some("post_99"),
        );
        assert_eq!(uri_key, "at://did:plc:abc123/app.bsky.feed.post/3k2xyz");

        let via_legacy_arg =
            canonical_bot_thread_key(None, Some("at://did:plc:abc123/app.bsky.feed.post/3k2xyz"));
        assert_eq!(via_legacy_arg, uri_key);

        let handle_uri = canonical_bot_thread_key(
            Some("at://Alice.Bsky.Social/app.bsky.feed.post/3k2xyz"),
            None,
        );
        assert_eq!(
            handle_uri,
            "at://alice.bsky.social/app.bsky.feed.post/3k2xyz"
        );

        assert_eq!(canonical_bot_thread_key(None, Some("post_99")), "post:post_99");
        assert_eq!(canonical_bot_thread_key(Some("   "), Some("  ")), "thread:unknown");
    }

    #[test]
    fn normalize_atproto_rkey_from_id_produces_valid_deterministic_keys() {
        assert_eq!(normalize_atproto_rkey_from_id("cre_01abc-def:v1~2"), "cre_01abc-def:v1~2");
        assert_eq!(normalize_atproto_rkey_from_id("  post_42  "), "post_42");

        let dot = normalize_atproto_rkey_from_id(".");
        let dotdot = normalize_atproto_rkey_from_id("..");
        let empty = normalize_atproto_rkey_from_id("   ");
        assert_valid_rkey(&dot);
        assert_valid_rkey(&dotdot);
        assert_valid_rkey(&empty);
        assert_ne!(dot, dotdot);

        // Collision resistance across distinct invalid characters
        let slash = normalize_atproto_rkey_from_id("creation/foo/bar");
        let query = normalize_atproto_rkey_from_id("creation?foo?bar");
        assert_valid_rkey(&slash);
        assert_valid_rkey(&query);
        assert_ne!(slash, query);
        assert_eq!(slash, normalize_atproto_rkey_from_id("creation/foo/bar"));

        // Overlong ID (> 512 bytes) truncates deterministically within 512 bytes
        let overlong = "k".repeat(700);
        let norm_long = normalize_atproto_rkey_from_id(&overlong);
        assert_valid_rkey(&norm_long);
        assert_eq!(norm_long.len(), MAX_ATPROTO_RKEY_BYTES);
    }

    #[test]
    fn canonical_bot_thread_key_multibyte_utf8_cjk_emoji_no_panic() {
        assert_eq!(canonical_bot_thread_key(Some("中文帖子"), None), "中文帖子");
        assert_eq!(canonical_bot_thread_key(None, Some("帖子123")), "post:帖子123");
        assert_eq!(
            canonical_bot_thread_key(Some("at://中文/app.bsky.feed.post/1"), None),
            "at://中文/app.bsky.feed.post/1"
        );
        assert_eq!(canonical_bot_thread_key(Some("ab🚀"), None), "ab🚀");
        assert_eq!(canonical_bot_thread_key(Some("小红书"), None), "小红书");
        assert_eq!(canonical_bot_thread_key(Some("你好世界"), None), "你好世界");

        // Case-normalized AT-URI parity remains intact alongside multi-byte safety
        assert_eq!(
            canonical_bot_thread_key(
                Some("AT://DID:PLC:abc123/app.bsky.feed.post/3k2xyz/"),
                None
            ),
            canonical_bot_thread_key(
                None,
                Some("at://did:plc:abc123/app.bsky.feed.post/3k2xyz")
            )
        );
    }
}
