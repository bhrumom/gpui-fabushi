//! Zero-dependency `std` helpers for `fabushi_subscription`:
//! RFC 4648 Base64 (standard & URL-safe no-pad), lowercase hex, UTC civil-calendar math,
//! ASN.1 DER X.509 SPKI RSA extraction, and compact 3-part JWS splitting.

use crate::error::SubscriptionError;

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";
const B64_STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
/// DER value bytes for OID `1.2.840.113549.1.1.1` (`rsaEncryption`).
const RSA_ENCRYPTION_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const DAY_SECS: i64 = 86_400;
const DAY_MS: i64 = DAY_SECS * 1_000;

pub(crate) fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= std::hint::black_box(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX_LOWER[(b >> 4) as usize] as char);
        out.push(HEX_LOWER[(b & 0x0f) as usize] as char);
    }
    out
}

pub(crate) fn hex_decode(input: &str) -> Result<Vec<u8>, &'static str> {
    let bytes = input.as_bytes();
    if bytes.len() % 2 != 0 {
        return Err("odd hex length");
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = hex_nibble(pair[0]).ok_or("invalid hex character")?;
        let lo = hex_nibble(pair[1]).ok_or("invalid hex character")?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn b64_std_encode(input: &[u8]) -> String {
    b64_encode(input, B64_STD, true)
}

pub(crate) fn b64_url_encode_no_pad(input: &[u8]) -> String {
    b64_encode(input, B64_URL, false)
}

fn b64_encode(input: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(alphabet[((n >> 18) & 0x3f) as usize] as char);
        out.push(alphabet[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(alphabet[((n >> 6) & 0x3f) as usize] as char);
        } else if pad {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(alphabet[(n & 0x3f) as usize] as char);
        } else if pad {
            out.push('=');
        }
    }
    out
}

pub(crate) fn b64_std_decode(input: &[u8]) -> Result<Vec<u8>, &'static str> {
    b64_decode(input, false, true)
}

pub(crate) fn b64_url_decode_no_pad(input: &[u8]) -> Result<Vec<u8>, &'static str> {
    b64_decode(input, true, false)
}

fn b64_val(b: u8, url_safe: bool) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' if !url_safe => Some(62),
        b'/' if !url_safe => Some(63),
        b'-' if url_safe => Some(62),
        b'_' if url_safe => Some(63),
        _ => None,
    }
}

fn b64_decode(input: &[u8], url_safe: bool, require_pad: bool) -> Result<Vec<u8>, &'static str> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let data = if require_pad {
        if input.len() % 4 != 0 {
            return Err("invalid base64 length");
        }
        if input.ends_with(b"==") {
            &input[..input.len() - 2]
        } else if input.ends_with(b"=") {
            &input[..input.len() - 1]
        } else {
            input
        }
    } else {
        if input.contains(&b'=') {
            return Err("unexpected base64url padding");
        }
        input
    };
    let rem = data.len() % 4;
    if rem == 1 {
        return Err("invalid base64 trailing byte");
    }
    let mut out = Vec::with_capacity((data.len() * 3) / 4);
    let mut iter = data.chunks_exact(4);
    for quad in &mut iter {
        let a = b64_val(quad[0], url_safe).ok_or("invalid base64 byte")? as u32;
        let b = b64_val(quad[1], url_safe).ok_or("invalid base64 byte")? as u32;
        let c = b64_val(quad[2], url_safe).ok_or("invalid base64 byte")? as u32;
        let d = b64_val(quad[3], url_safe).ok_or("invalid base64 byte")? as u32;
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push((n >> 16) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
    }
    let tail = iter.remainder();
    if tail.len() == 2 {
        let a = b64_val(tail[0], url_safe).ok_or("invalid base64 byte")?;
        let b = b64_val(tail[1], url_safe).ok_or("invalid base64 byte")?;
        if b & 0x0f != 0 {
            return Err("non-zero base64 trailing bits");
        }
        out.push((a << 2) | (b >> 4));
    } else if tail.len() == 3 {
        let a = b64_val(tail[0], url_safe).ok_or("invalid base64 byte")?;
        let b = b64_val(tail[1], url_safe).ok_or("invalid base64 byte")?;
        let c = b64_val(tail[2], url_safe).ok_or("invalid base64 byte")?;
        if c & 0x03 != 0 {
            return Err("non-zero base64 trailing bits");
        }
        out.push((a << 2) | (b >> 4));
        out.push((b << 4) | (c >> 2));
    }
    Ok(out)
}

/// Converts days since Unix epoch (`1970-01-01 = 0`) to proleptic Gregorian `(year, month, day)`.
/// Howard Hinnant's exact O(1) civil calendar algorithm.
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}

/// Converts proleptic Gregorian `(year, month, day)` to days since Unix epoch (`1970-01-01 = 0`).
pub(crate) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Formats epoch milliseconds as RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`), falling back to Unix epoch
/// if the timestamp falls outside valid 4-digit RFC 3339 calendar bounds.
pub(crate) fn format_rfc3339_utc_ms(epoch_ms: i64) -> String {
    let secs = epoch_ms.div_euclid(1_000);
    let days = secs.div_euclid(DAY_SECS);
    let sod = secs.rem_euclid(DAY_SECS) as u32;
    let (year, month, day) = civil_from_days(days);
    if !(0..=9999).contains(&year) {
        return "1970-01-01T00:00:00Z".to_string();
    }
    let hour = sod / 3_600;
    let min = (sod % 3_600) / 60;
    let sec = sod % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Returns `(monday_00_utc_ms, next_monday_00_utc_ms)` containing `now_ms`.
pub(crate) fn iso_week_bounds_ms(now_ms: i64) -> (i64, i64) {
    let days = now_ms.div_euclid(DAY_MS);
    // 1970-01-01 was Thursday (offset +3 from Monday).
    let days_since_monday = (days + 3).rem_euclid(7);
    let week_start = days
        .saturating_sub(days_since_monday)
        .saturating_mul(DAY_MS);
    (week_start, week_start.saturating_add(7 * DAY_MS))
}

/// Returns `(first_of_month_00_utc_ms, first_of_next_month_00_utc_ms)` containing `now_ms`.
pub(crate) fn utc_month_bounds_ms(now_ms: i64) -> (i64, i64) {
    let days = now_ms.div_euclid(DAY_MS);
    let (year, month, _) = civil_from_days(days);
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let start_ms = days_from_civil(year, month, 1).saturating_mul(DAY_MS);
    let end_ms = days_from_civil(next_year, next_month, 1).saturating_mul(DAY_MS);
    (start_ms, end_ms)
}

/// Splits a compact 3-part JWS/JWT (`header.payload.signature`), rejecting missing/empty/extra parts.
pub(crate) fn split_jws_parts<'a>(
    token: &'a str,
    label: &str,
) -> Result<(&'a str, &'a str, &'a str), SubscriptionError> {
    let mut parts = token.trim().split('.');
    let h = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SubscriptionError::InvalidJwt(format!("missing {label} header")))?;
    let p = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SubscriptionError::InvalidJwt(format!("missing {label} payload")))?;
    let s = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SubscriptionError::InvalidJwt(format!("missing {label} signature")))?;
    if parts.next().is_some() {
        return Err(SubscriptionError::InvalidJwt(format!(
            "{label} must have exactly 3 dot-separated segments"
        )));
    }
    Ok((h, p, s))
}

fn read_der_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&len_byte, rest) = rest.split_first()?;
    let (len, rest) = if len_byte < 0x80 {
        (len_byte as usize, rest)
    } else {
        let num_bytes = (len_byte & 0x7f) as usize;
        if num_bytes == 0 || num_bytes > 4 || rest.len() < num_bytes {
            return None;
        }
        let mut len = 0usize;
        for &b in &rest[..num_bytes] {
            len = (len << 8) | (b as usize);
        }
        if len < 0x80 || (num_bytes > 1 && rest[0] == 0) {
            return None;
        }
        (len, &rest[num_bytes..])
    };
    if rest.len() < len {
        return None;
    }
    Some((tag, &rest[..len], &rest[len..]))
}

fn read_oid_subidentifier(bytes: &[u8]) -> Option<(u64, &[u8])> {
    let mut arc: u64 = 0;
    for (idx, &b) in bytes.iter().enumerate() {
        // Reject non-minimal leading 0x80 and guard against >9 continuation bytes (63+ bits).
        if (idx == 0 && b == 0x80) || idx >= 9 {
            return None;
        }
        arc = arc.checked_mul(128)?.checked_add(u64::from(b & 0x7f))?;
        if b & 0x80 == 0 {
            return Some((arc, &bytes[idx + 1..]));
        }
    }
    None
}

fn format_der_oid(bytes: &[u8]) -> String {
    let Some((first, mut rest)) = read_oid_subidentifier(bytes) else {
        return String::new();
    };
    let (arc0, arc1) = if first < 80 {
        (first / 40, first % 40)
    } else {
        (2, first - 80)
    };
    let mut out = format!("{arc0}.{arc1}");
    while !rest.is_empty() {
        let Some((arc, next)) = read_oid_subidentifier(rest) else {
            break;
        };
        out.push('.');
        out.push_str(&arc.to_string());
        rest = next;
    }
    out
}

/// If `der` is an X.509 `SubjectPublicKeyInfo` (`SEQUENCE { SEQUENCE { OID, ... }, BIT STRING }`),
/// verifies OID `1.2.840.113549.1.1.1` (`rsaEncryption`) and returns `Some(Ok(pkcs1_bytes))` or
/// `Some(Err(...))` for non-RSA SPKI keys. Returns `None` when `der` is not an SPKI structure
/// (allowing raw PKCS#1 `RSAPublicKey` fallback).
pub(crate) fn try_extract_rsa_pkcs1_from_spki(
    der: &[u8],
) -> Option<Result<Vec<u8>, SubscriptionError>> {
    let (0x30, outer, trailing) = read_der_tlv(der)? else {
        return None;
    };
    if !trailing.is_empty() {
        return None;
    }
    let (0x30, alg_id, after_alg) = read_der_tlv(outer)? else {
        return None;
    };
    let (0x06, oid_bytes, _) = read_der_tlv(alg_id)? else {
        return None;
    };
    let (0x03, bit_string, after_bits) = read_der_tlv(after_alg)? else {
        return None;
    };
    if !after_bits.is_empty() || bit_string.first() != Some(&0x00) {
        return None;
    }
    if oid_bytes != RSA_ENCRYPTION_OID {
        return Some(Err(SubscriptionError::InvalidKeyMaterial(format!(
            "expected RSA public key OID (1.2.840.113549.1.1.1), got {}",
            format_der_oid(oid_bytes)
        ))));
    }
    Some(Ok(bit_string[1..].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_base64_calendar_and_spki_edge_cases() {
        assert_eq!(hex_encode(&[0x00, 0xab, 0xff]), "00abff");
        assert_eq!(hex_decode("00ABff").unwrap(), vec![0x00, 0xab, 0xff]);
        assert!(hex_decode("abc").is_err());
        assert!(hex_decode("zz").is_err());

        for input in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar", &[0xfb, 0xff, 0xfe]] {
            let s = b64_std_encode(input);
            assert_eq!(b64_std_decode(s.as_bytes()).unwrap(), input);
            let u = b64_url_encode_no_pad(input);
            assert!(!u.contains('='));
            assert_eq!(b64_url_decode_no_pad(u.as_bytes()).unwrap(), input);
        }
        assert!(b64_std_decode(b"Zm9v").is_ok());
        assert!(b64_std_decode(b"Zm9").is_err());
        assert!(b64_url_decode_no_pad(b"Zm8=").is_err());
        assert!(b64_url_decode_no_pad(b"AB").is_err()); // non-zero trailing bits

        // Calendar leap year, negative epoch, and year rollover
        assert_eq!(format_rfc3339_utc_ms(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_rfc3339_utc_ms(-1_000), "1969-12-31T23:59:59Z");
        assert_eq!(
            format_rfc3339_utc_ms(days_from_civil(2024, 2, 29) * DAY_MS),
            "2024-02-29T00:00:00Z"
        );
        let feb_leap = days_from_civil(2024, 2, 15) * DAY_MS;
        assert_eq!(
            utc_month_bounds_ms(feb_leap),
            (days_from_civil(2024, 2, 1) * DAY_MS, days_from_civil(2024, 3, 1) * DAY_MS)
        );
        assert_eq!(format_der_oid(RSA_ENCRYPTION_OID), "1.2.840.113549.1.1.1");
        // X.690 root arc 2 (first >= 80, including >= 120 and multi-byte first subidentifier).
        assert_eq!(format_der_oid(&[0x55, 0x04, 0x03]), "2.5.4.3");
        assert_eq!(format_der_oid(&[0x78, 0x01]), "2.40.1");
        assert_eq!(format_der_oid(&[0x88, 0x37, 0x03]), "2.999.3");
        // Overlong >9-byte continuation sequence stops cleanly without panic or overflow.
        let overlong = [0x2a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        assert_eq!(format_der_oid(&overlong), "1.2");
    }
}
