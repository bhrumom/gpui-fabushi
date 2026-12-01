//! MST key depth (fanout-4 SHA-256), common prefix length, and MST key syntax validation.

use sha2::{Digest, Sha256};

use crate::error::{AtprotoError, Result};
use crate::syntax::record_key::is_valid_rkey_byte;

/// Maximum permitted byte length of an ATProto MST key (`<collection>/<rkey>`).
pub const MAX_MST_KEY_LEN: usize = 1024;

/// Computes the deterministic ATProto MST layer/height of `key`:
/// counts leading 2-bit zero pairs in `SHA-256(key)` (fanout = 4).
pub fn mst_key_depth(key: &[u8]) -> u32 {
    let hash = Sha256::digest(key);
    let mut zeros = 0u32;
    for &byte in hash.iter() {
        if byte & 0xC0 != 0 {
            break;
        }
        if byte == 0x00 {
            zeros += 4;
            continue;
        }
        if byte & 0xFC == 0x00 {
            zeros += 3;
        } else if byte & 0xF0 == 0x00 {
            zeros += 2;
        } else {
            zeros += 1;
        }
        break;
    }
    zeros
}

/// Computes the shared leading byte length between two byte slices.
pub fn common_prefix_len(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

/// Validates an ATProto MST key string (`<seg1>/<seg2>`, `1..=1024` ASCII bytes,
/// `[A-Za-z0-9._:~-]`, neither segment empty nor `.` nor `..`).
pub fn is_valid_mst_key(key: &str) -> bool {
    if key.is_empty() || key.len() > MAX_MST_KEY_LEN || !key.is_ascii() {
        return false;
    }
    let Some((coll, rkey)) = key.split_once('/') else {
        return false;
    };
    if coll.is_empty() || rkey.is_empty() || rkey.contains('/') {
        return false;
    }
    if coll == "." || coll == ".." || rkey == "." || rkey == ".." {
        return false;
    }
    coll.bytes().all(is_valid_rkey_byte) && rkey.bytes().all(is_valid_rkey_byte)
}

/// Validates an MST key byte slice as valid UTF-8 and valid ATProto MST key syntax.
pub fn validate_mst_key_bytes(key: &[u8]) -> Result<&str> {
    let s = std::str::from_utf8(key)
        .map_err(|_| AtprotoError::InvalidMstStructure("MST key is not valid UTF-8".to_owned()))?;
    if !is_valid_mst_key(s) {
        return Err(AtprotoError::InvalidMstStructure(format!(
            "invalid MST key '{s}'"
        )));
    }
    Ok(s)
}
