//! Zero-dependency RFC 4648 (Base32/Base64), Base58BTC, Hex, UUID v4, and constant-time equality
//! primitives for `atproto_core` and downstream ATProto/Bluesky services.

use std::hint::black_box;

use crate::error::{AtprotoError, Result};

const BASE32_LOWER_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
const BASE58_BTC_ALPHABET: &[u8; 58] =
    b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
const BASE64_STD_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const BASE64_URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

/// Constant-time equality comparison for equal- or unequal-length byte slices.
///
/// Uses `std::hint::black_box` to inhibit early-exit short-circuit optimizations on content bytes.
#[inline]
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= black_box(x ^ y);
    }
    black_box(diff) == 0
}

/// Encodes `bytes` as lowercase RFC 4648 Base32 without padding (`a-z`, `2-7`).
pub fn base32_lower_nopad_encode(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let out_len = (bytes.len() * 8).div_ceil(5);
    let mut out = String::with_capacity(out_len);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for &b in bytes {
        buf = (buf << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((buf >> bits) & 0x1f) as usize;
            out.push(BASE32_LOWER_ALPHABET[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((buf << (5 - bits)) & 0x1f) as usize;
        out.push(BASE32_LOWER_ALPHABET[idx] as char);
    }
    out
}

/// Strictly decodes lowercase RFC 4648 Base32 without padding, rejecting invalid characters,
/// invalid lengths, and non-zero trailing bits.
pub fn base32_lower_nopad_decode(input: &[u8]) -> std::result::Result<Vec<u8>, String> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    if matches!(input.len() % 8, 1 | 3 | 6) {
        return Err(format!("invalid unpadded base32 length {}", input.len()));
    }
    let mut out = Vec::with_capacity((input.len() * 5) / 8);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for (idx, &ch) in input.iter().enumerate() {
        let val = match ch {
            b'a'..=b'z' => ch - b'a',
            b'2'..=b'7' => (ch - b'2') + 26,
            _ => {
                return Err(format!(
                    "invalid base32lower byte 0x{ch:02x} at position {idx}"
                ));
            }
        };
        buf = (buf << 5) | u32::from(val);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    if bits > 0 {
        let trailing_mask = (1u32 << bits) - 1;
        if (buf & trailing_mask) != 0 {
            return Err("non-zero trailing bits in base32lower input".to_owned());
        }
    }
    Ok(out)
}

/// Encodes `bytes` using the Bitcoin Base58 alphabet (`base58btc`), preserving leading zero bytes.
pub fn base58btc_encode(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let leading_zeros = bytes.iter().take_while(|&&b| b == 0).count();
    let capacity = (bytes.len() - leading_zeros) * 138 / 100 + 1;
    let mut digits = vec![0u8; capacity];
    let mut length = 0usize;

    for &byte in &bytes[leading_zeros..] {
        let mut carry = u32::from(byte);
        let mut i = 0usize;
        while carry != 0 || i < length {
            carry += 256 * u32::from(digits[i]);
            digits[i] = (carry % 58) as u8;
            carry /= 58;
            i += 1;
        }
        length = i;
    }

    let mut out = String::with_capacity(leading_zeros + length);
    for _ in 0..leading_zeros {
        out.push('1');
    }
    for &d in digits[..length].iter().rev() {
        out.push(BASE58_BTC_ALPHABET[usize::from(d)] as char);
    }
    out
}

/// Decodes a Bitcoin Base58 (`base58btc`) string into raw bytes, preserving leading `'1'` zeros.
pub fn base58btc_decode(input: &str) -> std::result::Result<Vec<u8>, String> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let bytes = input.as_bytes();
    let leading_ones = bytes.iter().take_while(|&&b| b == b'1').count();
    let capacity = (bytes.len() - leading_ones) * 733 / 1000 + 1;
    let mut out_be = vec![0u8; capacity];
    let mut length = 0usize;

    for (idx, &ch) in bytes[leading_ones..].iter().enumerate() {
        let val = decode_base58_byte(ch).ok_or_else(|| {
            format!(
                "invalid base58btc byte 0x{ch:02x} at position {}",
                leading_ones + idx
            )
        })?;
        let mut carry = u32::from(val);
        let mut i = 0usize;
        while carry != 0 || i < length {
            carry += 58 * u32::from(out_be[i]);
            out_be[i] = (carry & 0xff) as u8;
            carry >>= 8;
            i += 1;
        }
        length = i;
    }

    let mut result = Vec::with_capacity(leading_ones + length);
    result.resize(leading_ones, 0u8);
    result.extend(out_be[..length].iter().rev().copied());
    Ok(result)
}

#[inline]
fn decode_base58_byte(ch: u8) -> Option<u8> {
    match ch {
        b'1'..=b'9' => Some(ch - b'1'),
        b'A'..=b'H' => Some(ch - b'A' + 9),
        b'J'..=b'N' => Some(ch - b'J' + 17),
        b'P'..=b'Z' => Some(ch - b'P' + 22),
        b'a'..=b'k' => Some(ch - b'a' + 33),
        b'm'..=b'z' => Some(ch - b'm' + 44),
        _ => None,
    }
}

fn base64_encode_with(bytes: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let out_len = if pad {
        bytes.len().div_ceil(3) * 4
    } else {
        (bytes.len() * 4).div_ceil(3)
    };
    let mut out = String::with_capacity(out_len);
    let mut chunks = bytes.chunks_exact(3);
    for chunk in &mut chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(alphabet[((n >> 18) & 0x3f) as usize] as char);
        out.push(alphabet[((n >> 12) & 0x3f) as usize] as char);
        out.push(alphabet[((n >> 6) & 0x3f) as usize] as char);
        out.push(alphabet[(n & 0x3f) as usize] as char);
    }
    let rem = chunks.remainder();
    match rem.len() {
        1 => {
            let n = u32::from(rem[0]) << 16;
            out.push(alphabet[((n >> 18) & 0x3f) as usize] as char);
            out.push(alphabet[((n >> 12) & 0x3f) as usize] as char);
            if pad {
                out.push('=');
                out.push('=');
            }
        }
        2 => {
            let n = (u32::from(rem[0]) << 16) | (u32::from(rem[1]) << 8);
            out.push(alphabet[((n >> 18) & 0x3f) as usize] as char);
            out.push(alphabet[((n >> 12) & 0x3f) as usize] as char);
            out.push(alphabet[((n >> 6) & 0x3f) as usize] as char);
            if pad {
                out.push('=');
            }
        }
        _ => {}
    }
    out
}

#[derive(Clone, Copy)]
enum PaddingMode {
    Canonical,
    Forbid,
    Indifferent,
}

#[inline]
fn decode_b64_byte(ch: u8, url_safe: bool) -> Option<u8> {
    match ch {
        b'A'..=b'Z' => Some(ch - b'A'),
        b'a'..=b'z' => Some(ch - b'a' + 26),
        b'0'..=b'9' => Some(ch - b'0' + 52),
        b'+' if !url_safe => Some(62),
        b'/' if !url_safe => Some(63),
        b'-' if url_safe => Some(62),
        b'_' if url_safe => Some(63),
        _ => None,
    }
}

fn base64_decode_with(
    input: &[u8],
    url_safe: bool,
    padding: PaddingMode,
) -> std::result::Result<Vec<u8>, String> {
    if input.is_empty() {
        return Ok(Vec::new());
    }

    let pad_count = input.iter().rev().take_while(|&&b| b == b'=').count();
    if pad_count > 2 {
        return Err("excessive base64 padding".to_owned());
    }
    match padding {
        PaddingMode::Forbid if pad_count > 0 => {
            return Err("unexpected '=' padding in unpadded base64".to_owned());
        }
        PaddingMode::Canonical if !input.len().is_multiple_of(4) => {
            return Err(format!("invalid padded base64 length {}", input.len()));
        }
        PaddingMode::Indifferent if pad_count > 0 && !input.len().is_multiple_of(4) => {
            return Err(format!("invalid padded base64 length {}", input.len()));
        }
        _ => {}
    }

    let data = &input[..input.len() - pad_count];
    if data.len() % 4 == 1 {
        return Err(format!("invalid base64 data length {}", data.len()));
    }
    if pad_count > 0 && (data.len() + pad_count) % 4 != 0 {
        return Err("misaligned base64 padding".to_owned());
    }
    if pad_count == 1 && data.len() % 4 != 3 {
        return Err("invalid single '=' padding".to_owned());
    }
    if pad_count == 2 && data.len() % 4 != 2 {
        return Err("invalid double '==' padding".to_owned());
    }

    let mut out = Vec::with_capacity((data.len() / 4) * 3 + (data.len() % 4));
    let mut chunks = data.chunks_exact(4);
    for (chunk_idx, chunk) in (&mut chunks).enumerate() {
        let base = chunk_idx * 4;
        let a = decode_b64_byte(chunk[0], url_safe)
            .ok_or_else(|| format!("invalid base64 byte at position {base}"))?;
        let b = decode_b64_byte(chunk[1], url_safe)
            .ok_or_else(|| format!("invalid base64 byte at position {}", base + 1))?;
        let c = decode_b64_byte(chunk[2], url_safe)
            .ok_or_else(|| format!("invalid base64 byte at position {}", base + 2))?;
        let d = decode_b64_byte(chunk[3], url_safe)
            .ok_or_else(|| format!("invalid base64 byte at position {}", base + 3))?;
        let n = (u32::from(a) << 18) | (u32::from(b) << 12) | (u32::from(c) << 6) | u32::from(d);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
    }

    let rem = chunks.remainder();
    let base = data.len() - rem.len();
    match rem.len() {
        0 => {}
        2 => {
            let a = decode_b64_byte(rem[0], url_safe)
                .ok_or_else(|| format!("invalid base64 byte at position {base}"))?;
            let b = decode_b64_byte(rem[1], url_safe)
                .ok_or_else(|| format!("invalid base64 byte at position {}", base + 1))?;
            if (b & 0x0f) != 0 {
                return Err("non-zero trailing bits in base64 input".to_owned());
            }
            out.push((a << 2) | (b >> 4));
        }
        3 => {
            let a = decode_b64_byte(rem[0], url_safe)
                .ok_or_else(|| format!("invalid base64 byte at position {base}"))?;
            let b = decode_b64_byte(rem[1], url_safe)
                .ok_or_else(|| format!("invalid base64 byte at position {}", base + 1))?;
            let c = decode_b64_byte(rem[2], url_safe)
                .ok_or_else(|| format!("invalid base64 byte at position {}", base + 2))?;
            if (c & 0x03) != 0 {
                return Err("non-zero trailing bits in base64 input".to_owned());
            }
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        }
        _ => unreachable!("remainder length 1 rejected above"),
    }

    Ok(out)
}

/// Encodes `bytes` as standard padded RFC 4648 Base64 (`+`, `/`, `=`).
pub fn base64_std_encode(bytes: &[u8]) -> String {
    base64_encode_with(bytes, BASE64_STD_ALPHABET, true)
}

/// Encodes `bytes` as standard unpadded RFC 4648 Base64 (`+`, `/`).
pub fn base64_std_nopad_encode(bytes: &[u8]) -> String {
    base64_encode_with(bytes, BASE64_STD_ALPHABET, false)
}

/// Decodes standard padded RFC 4648 Base64, rejecting invalid characters or non-zero trailing bits.
pub fn base64_std_decode(input: &[u8]) -> std::result::Result<Vec<u8>, String> {
    base64_decode_with(input, false, PaddingMode::Canonical)
}

/// Decodes standard RFC 4648 Base64 with indifferent padding, rejecting URL-safe chars and
/// non-zero trailing bits (used by ATProto JSON `$bytes`).
pub fn base64_std_indifferent_decode(input: &[u8]) -> std::result::Result<Vec<u8>, String> {
    base64_decode_with(input, false, PaddingMode::Indifferent)
}

/// Encodes `bytes` as URL-safe unpadded RFC 4648 Base64 (`-`, `_`).
pub fn base64_url_nopad_encode(bytes: &[u8]) -> String {
    base64_encode_with(bytes, BASE64_URL_ALPHABET, false)
}

/// Decodes URL-safe unpadded RFC 4648 Base64 (`-`, `_`), rejecting padding and trailing bits.
pub fn base64_url_nopad_decode(input: &[u8]) -> std::result::Result<Vec<u8>, String> {
    base64_decode_with(input, true, PaddingMode::Forbid)
}

/// Encodes `bytes` to lowercase hexadecimal string.
pub fn hex_encode_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX_LOWER[(b >> 4) as usize] as char);
        out.push(HEX_LOWER[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decodes a hexadecimal string (lowercase or uppercase) into raw bytes.
pub fn hex_decode(input: &str) -> std::result::Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err(format!("odd hex string length {}", bytes.len()));
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for (idx, pair) in bytes.chunks_exact(2).enumerate() {
        let hi = decode_hex_nibble(pair[0])
            .ok_or_else(|| format!("invalid hex byte at position {}", idx * 2))?;
        let lo = decode_hex_nibble(pair[1])
            .ok_or_else(|| format!("invalid hex byte at position {}", idx * 2 + 1))?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

#[inline]
fn decode_hex_nibble(ch: u8) -> Option<u8> {
    match ch {
        b'0'..=b'9' => Some(ch - b'0'),
        b'a'..=b'f' => Some(ch - b'a' + 10),
        b'A'..=b'F' => Some(ch - b'A' + 10),
        _ => None,
    }
}

/// Generates a CSPRNG RFC 4122 Version 4 UUID hyphenated lowercase string (`8-4-4-4-12`).
pub fn uuid_v4_string() -> Result<String> {
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b)
        .map_err(|e| AtprotoError::Crypto(format!("OS CSPRNG failure generating UUID v4: {e}")))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    Ok(format_uuid_v4(&b))
}

fn format_uuid_v4(b: &[u8; 16]) -> String {
    let mut out = String::with_capacity(36);
    for (idx, &byte) in b.iter().enumerate() {
        if matches!(idx, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push(HEX_LOWER[(byte >> 4) as usize] as char);
        out.push(HEX_LOWER[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ct_eq_matches_exact_bytes_and_rejects_mismatches() {
        assert!(ct_eq(b"", b""));
        assert!(ct_eq(b"secret-token-123", b"secret-token-123"));
        assert!(!ct_eq(b"secret-token-123", b"secret-token-124"));
        assert!(!ct_eq(b"short", b"longer"));
    }

    #[test]
    fn base32_lower_nopad_roundtrip_and_strict_trailing_bits() {
        for (raw, expected) in [
            (&b""[..], ""),
            (&b"f"[..], "my"),
            (&b"fo"[..], "mzxq"),
            (&b"foo"[..], "mzxw6"),
            (&b"foob"[..], "mzxw6yq"),
            (&b"fooba"[..], "mzxw6ytb"),
            (&b"foobar"[..], "mzxw6ytboi"),
        ] {
            let enc = base32_lower_nopad_encode(raw);
            assert_eq!(enc, expected);
            assert_eq!(base32_lower_nopad_decode(enc.as_bytes()).unwrap(), raw);
        }
        // Uppercase, padding, invalid lengths, and non-zero trailing bits must fail.
        assert!(base32_lower_nopad_decode(b"MY").is_err());
        assert!(base32_lower_nopad_decode(b"my======").is_err());
        assert!(base32_lower_nopad_decode(b"a").is_err());
        assert!(base32_lower_nopad_decode(b"mz").is_err());
    }

    #[test]
    fn base58btc_roundtrip_with_leading_zeros() {
        for (raw, expected) in [
            (&b""[..], ""),
            (&[0u8][..], "1"),
            (&[0, 0, 0, 1][..], "1112"),
            (&b"Hello World!"[..], "2NEpo7TZRRrLZSi2U"),
        ] {
            let enc = base58btc_encode(raw);
            assert_eq!(enc, expected);
            assert_eq!(base58btc_decode(&enc).unwrap(), raw);
        }
        assert!(base58btc_decode("0OIl").is_err());
    }

    #[test]
    fn base64_variants_enforce_padding_and_trailing_bits() {
        let sample = b"hello\xff\xfe\xfd!";
        let std_p = base64_std_encode(sample);
        let std_np = base64_std_nopad_encode(sample);
        let url_np = base64_url_nopad_encode(sample);

        assert_eq!(base64_std_decode(std_p.as_bytes()).unwrap(), sample);
        assert_eq!(
            base64_std_indifferent_decode(std_p.as_bytes()).unwrap(),
            sample
        );
        assert_eq!(
            base64_std_indifferent_decode(std_np.as_bytes()).unwrap(),
            sample
        );
        assert_eq!(base64_url_nopad_decode(url_np.as_bytes()).unwrap(), sample);

        // Cross-alphabet and non-zero trailing bit rejection
        assert!(base64_std_indifferent_decode(url_np.as_bytes()).is_err());
        assert!(base64_url_nopad_decode(std_np.as_bytes()).is_err());
        assert!(base64_url_nopad_decode(b"Zm8=").is_err());
        assert!(base64_std_indifferent_decode(b"AB").is_err()); // non-zero trailing bits
        assert!(base64_std_decode(b"Zm8").is_err()); // missing canonical padding
    }

    #[test]
    fn hex_and_uuid_v4_formats_are_valid() {
        assert_eq!(hex_encode_lower(&[0x00, 0xab, 0xff]), "00abff");
        assert_eq!(hex_decode("00ABff").unwrap(), vec![0x00, 0xab, 0xff]);
        assert!(hex_decode("abc").is_err());
        assert!(hex_decode("zz").is_err());

        let u1 = uuid_v4_string().unwrap();
        let u2 = uuid_v4_string().unwrap();
        assert_eq!(u1.len(), 36);
        assert_ne!(u1, u2);
        assert_eq!(u1.as_bytes()[14], b'4');
        assert!(matches!(u1.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
    }
}
