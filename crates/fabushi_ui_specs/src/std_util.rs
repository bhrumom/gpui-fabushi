//! Zero-dependency `std` primitives for `fabushi_ui_specs`:
//! RFC 4648 Base64, FIPS 180-4 SHA-256, UUIDv4/v8 helpers, and ISO 8601 / RFC 3339 date/timestamp validators.

const B64_STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Pure-Rust FIPS 180-4 SHA-256 over a sequence of byte slices.
pub(crate) fn sha256_slices(chunks: &[&[u8]]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut block = [0u8; 64];
    let mut block_len = 0usize;
    let mut total_bits = 0u64;

    for &chunk in chunks {
        total_bits = total_bits.wrapping_add((chunk.len() as u64) * 8);
        let mut rest = chunk;
        while !rest.is_empty() {
            let take = (64 - block_len).min(rest.len());
            block[block_len..block_len + take].copy_from_slice(&rest[..take]);
            block_len += take;
            rest = &rest[take..];
            if block_len == 64 {
                compress_sha256(&mut state, &block);
                block_len = 0;
            }
        }
    }

    block[block_len] = 0x80;
    block_len += 1;
    if block_len > 56 {
        block[block_len..64].fill(0);
        compress_sha256(&mut state, &block);
        block_len = 0;
    }
    block[block_len..56].fill(0);
    block[56..64].copy_from_slice(&total_bits.to_be_bytes());
    compress_sha256(&mut state, &block);

    let mut out = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn compress_sha256(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for i in 0..16 {
        w[i] = u32::from_be_bytes([
            block[i * 4],
            block[i * 4 + 1],
            block[i * 4 + 2],
            block[i * 4 + 3],
        ]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *s = s.wrapping_add(v);
    }
}

/// Formats 16 bytes as canonical lowercase hyphenated UUID (`8-4-4-4-12`).
pub(crate) fn format_uuid(bytes: [u8; 16]) -> String {
    let mut out = String::with_capacity(36);
    for (i, b) in bytes.into_iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push(HEX_LOWER[(b >> 4) as usize] as char);
        out.push(HEX_LOWER[(b & 0x0f) as usize] as char);
    }
    out
}

/// Validates a canonical hyphenated RFC 4122 UUID v4 string (`8-4-4-4-12`).
pub(crate) fn is_canonical_uuid_v4(value: &str) -> bool {
    let b = value.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &ch) in b.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if ch != b'-' {
                return false;
            }
        } else if !ch.is_ascii_hexdigit() {
            return false;
        }
    }
    b[14] == b'4' && matches!(b[19], b'8' | b'9' | b'a' | b'b' | b'A' | b'B')
}

pub(crate) fn b64_std_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let n = ((chunk[0] as u32) << 16)
            | ((chunk.get(1).copied().unwrap_or(0) as u32) << 8)
            | (chunk.get(2).copied().unwrap_or(0) as u32);
        out.push(B64_STD[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64_STD[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64_STD[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_STD[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub(crate) fn b64_std_decode(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    if bytes.len() % 4 != 0 {
        return None;
    }
    let data = if bytes.ends_with(b"==") {
        &bytes[..bytes.len() - 2]
    } else if bytes.ends_with(b"=") {
        &bytes[..bytes.len() - 1]
    } else {
        bytes
    };
    if data.len() % 4 == 1 {
        return None;
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((data.len() * 3) / 4);
    let mut iter = data.chunks_exact(4);
    for q in &mut iter {
        let n = ((val(q[0])? as u32) << 18)
            | ((val(q[1])? as u32) << 12)
            | ((val(q[2])? as u32) << 6)
            | (val(q[3])? as u32);
        out.push((n >> 16) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
    }
    let tail = iter.remainder();
    if tail.len() == 2 {
        let (a, b) = (val(tail[0])?, val(tail[1])?);
        if b & 0x0f != 0 {
            return None;
        }
        out.push((a << 2) | (b >> 4));
    } else if tail.len() == 3 {
        let (a, b, c) = (val(tail[0])?, val(tail[1])?, val(tail[2])?);
        if c & 0x03 != 0 {
            return None;
        }
        out.push((a << 2) | (b >> 4));
        out.push((b << 4) | (c >> 2));
    }
    Some(out)
}

fn parse_ascii_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut acc = 0u32;
    for &b in bytes {
        acc = acc.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(acc)
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn is_valid_calendar_date_bytes(b: &[u8]) -> bool {
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let (Some(y), Some(m), Some(d)) = (
        parse_ascii_u32(&b[0..4]),
        parse_ascii_u32(&b[5..7]),
        parse_ascii_u32(&b[8..10]),
    ) else {
        return false;
    };
    (1..=12).contains(&m) && (1..=days_in_month(y, m)).contains(&d)
}

/// Validates a strict Gregorian `YYYY-MM-DD` calendar date.
pub(crate) fn is_valid_calendar_date(value: &str) -> bool {
    is_valid_calendar_date_bytes(value.as_bytes())
}

/// Validates an ISO-8601 / RFC-3339 timestamp (`YYYY-MM-DD`, or `YYYY-MM-DD[T|t| ]HH:MM:SS(.frac)?(Z|z|[+-]HH:?MM)`).
pub(crate) fn is_valid_iso_timestamp(value: &str) -> bool {
    if value.trim().is_empty() {
        return false;
    }
    let b = value.as_bytes();
    if is_valid_calendar_date_bytes(b) {
        return true;
    }
    if b.len() < 20 || !is_valid_calendar_date_bytes(&b[..10]) {
        return false;
    }
    if !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return false;
    }
    let (Some(hour), Some(min), Some(sec)) = (
        parse_ascii_u32(&b[11..13]),
        parse_ascii_u32(&b[14..16]),
        parse_ascii_u32(&b[17..19]),
    ) else {
        return false;
    };
    if hour > 23 || min > 59 || sec > 60 {
        return false;
    }
    let mut pos = 19;
    if b.get(pos) == Some(&b'.') {
        pos += 1;
        let frac_start = pos;
        while pos < b.len() && b[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos == frac_start {
            return false;
        }
    }
    let tz = &b[pos..];
    match tz {
        [b'Z' | b'z'] => true,
        [b'+' | b'-', h1, h2, b':', m1, m2] | [b'+' | b'-', h1, h2, m1, m2] => {
            matches!(
                (parse_ascii_u32(&[*h1, *h2]), parse_ascii_u32(&[*m1, *m2])),
                (Some(hh), Some(mm)) if hh <= 23 && mm <= 59
            )
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::avatar::{AvatarStyle, BloubShape, avatar_style_for_seed, named_silhouette};
    use crate::contracts::channels::{
        ChannelIcon, ChatTagKind, FileQuoteLines, FileQuoteTarget, chat_tag_references,
        deterministic_create_channel_id, file_quote_target, fold_mention_text,
        is_continue_stopped_message, is_follow_up_message, reference_name, without_own_name_label,
    };

    fn to_hex(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            s.push(HEX_LOWER[(b >> 4) as usize] as char);
            s.push(HEX_LOWER[(b & 0x0f) as usize] as char);
        }
        s
    }

    #[test]
    fn sha256_matches_nist_vectors_and_deterministic_channel_id() {
        assert_eq!(
            to_hex(&sha256_slices(&[b""])),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            to_hex(&sha256_slices(&[b"abc"])),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            to_hex(&sha256_slices(&[b"abcdbcdecdefdefgefghfghighijhijk", b"ijkljklmklmnlmnomnopnopq"])),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let id = deterministic_create_channel_id("idem-1");
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "8");
        assert_eq!(id, deterministic_create_channel_id("idem-1"));
    }

    #[test]
    fn uuid_dates_base64_and_pure_std_parsers_match_contracts() {
        assert!(is_canonical_uuid_v4("550e8400-e29b-41d4-a716-446655440000"));
        assert!(!is_canonical_uuid_v4("550e8400-e29b-11d4-a716-446655440000"));
        assert!(!is_canonical_uuid_v4("550e8400-e29b-41d4-c716-446655440000"));

        assert!(is_valid_calendar_date("2024-02-29"));
        assert!(!is_valid_calendar_date("2025-02-29"));
        assert!(!is_valid_calendar_date("1900-02-29"));
        assert!(is_valid_calendar_date("2000-02-29"));
        assert!(is_valid_iso_timestamp("2026-12-05T12:34:56.789Z"));
        assert!(is_valid_iso_timestamp("2026-12-05T12:34:56+08:00"));
        assert!(is_valid_iso_timestamp("2026-12-05T12:34:56+0800"));
        assert!(is_valid_iso_timestamp("2026-12-05"));
        assert!(!is_valid_iso_timestamp("2026-12-05T25:00:00Z"));
        assert!(!is_valid_iso_timestamp("not-a-date"));
        // Multi-byte UTF-8 straddling byte 10 must never panic.
        assert!(!is_valid_iso_timestamp("2026-12-0🎉00:00:00Z"));
        assert!(!is_valid_iso_timestamp("🎉🎉🎉🎉🎉🎉"));

        assert_eq!(b64_std_decode(&b64_std_encode(b"hello world")).unwrap(), b"hello world");
        assert!(b64_std_decode("not!valid").is_none());

        assert_eq!(named_silhouette("agent:fantome:face:12"), Some(BloubShape::Fantome));
        assert_eq!(named_silhouette("agent:canopy:flat:0"), Some(BloubShape::Meduse));
        assert_eq!(named_silhouette("agent:fantome:face:abc"), None);
        assert_eq!(avatar_style_for_seed("a:flat:7"), AvatarStyle::Flat);
        assert_eq!(avatar_style_for_seed("a:face:7"), AvatarStyle::Plush);
        assert!(ChannelIcon { name: "code-1".into(), hue: 120 }.is_valid());
        assert!(!ChannelIcon { name: "Code".into(), hue: 120 }.is_valid());

        assert_eq!(fold_mention_text("Café Éclair"), "cafe eclair");
        assert!(is_follow_up_message("Please Change that"));
        assert!(!is_follow_up_message("also_not_a_boundary"));
        assert!(is_continue_stopped_message("Keep Going!"));
        assert_eq!(without_own_name_label("**Atlas report**: Ready", "Atlas", false), "Ready");
        assert_eq!(reference_name("  hello\t\n  world  "), "hello world");

        let refs = chat_tag_references("hi @[Alice](agent:a1) and @[x](quote+uri:a%20b)");
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].kind, ChatTagKind::Agent);
        assert_eq!(refs[1].id, "a b");
        assert_eq!(
            file_quote_target("workspace-file:src/main.rs#L10-20"),
            Some(FileQuoteTarget::Workspace {
                path: "src/main.rs".into(),
                lines: Some(FileQuoteLines { start: 10, end: 20 }),
            })
        );
    }
}
