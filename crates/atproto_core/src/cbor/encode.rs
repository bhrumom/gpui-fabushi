//! Canonical DRISL-CBOR binary encoder (RFC 8949 deterministic encoding + DASL Tag 42).

use crate::cbor::{DrislValue, MAX_CBOR_DEPTH, drisl_key_cmp};
use crate::error::{AtprotoError, Result};

/// Encodes a `DrislValue` into canonical DRISL-CBOR bytes.
pub fn to_drisl_cbor(value: &DrislValue) -> Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(64);
    encode_value(value, &mut buf, 0)?;
    Ok(buf)
}

fn encode_value(value: &DrislValue, out: &mut Vec<u8>, depth: usize) -> Result<()> {
    if depth > MAX_CBOR_DEPTH {
        return Err(AtprotoError::DepthLimitExceeded);
    }
    match value {
        DrislValue::Null => out.push(0xF6),
        DrislValue::Bool(false) => out.push(0xF4),
        DrislValue::Bool(true) => out.push(0xF5),
        DrislValue::Integer(n) => {
            if *n >= 0 {
                write_head(0, *n as u64, out);
            } else {
                // Maps -1 -> 0, i64::MIN -> 0x7FFF_FFFF_FFFF_FFFF without overflow.
                let encoded = (-1i64).wrapping_sub(*n) as u64;
                write_head(1, encoded, out);
            }
        }
        DrislValue::Bytes(bytes) => {
            write_head(2, bytes.len() as u64, out);
            out.extend_from_slice(bytes);
        }
        DrislValue::String(s) => {
            let b = s.as_bytes();
            write_head(3, b.len() as u64, out);
            out.extend_from_slice(b);
        }
        DrislValue::Link(cid) => {
            // Tag 42 (0xD8 0x2A), byte string of length 37 (0x58 0x25), 0x00 multibase identity lead-in + 36B CIDv1
            out.extend_from_slice(&[0xD8, 0x2A, 0x58, 0x25, 0x00]);
            out.extend_from_slice(&cid.to_bytes());
        }
        DrislValue::Array(items) => {
            write_head(4, items.len() as u64, out);
            for item in items {
                encode_value(item, out, depth + 1)?;
            }
        }
        DrislValue::Map(map) => {
            let mut entries: Vec<(&String, &DrislValue)> = map.iter().collect();
            entries.sort_by(|(a, _), (b, _)| drisl_key_cmp(a, b));
            write_head(5, entries.len() as u64, out);
            for (k, v) in entries {
                let kb = k.as_bytes();
                write_head(3, kb.len() as u64, out);
                out.extend_from_slice(kb);
                encode_value(v, out, depth + 1)?;
            }
        }
    }
    Ok(())
}

#[inline]
fn write_head(major: u8, val: u64, out: &mut Vec<u8>) {
    let mt = major << 5;
    if val < 24 {
        out.push(mt | (val as u8));
    } else if val <= 0xFF {
        out.push(mt | 24);
        out.push(val as u8);
    } else if val <= 0xFFFF {
        out.push(mt | 25);
        out.extend_from_slice(&(val as u16).to_be_bytes());
    } else if val <= 0xFFFF_FFFF {
        out.push(mt | 26);
        out.extend_from_slice(&(val as u32).to_be_bytes());
    } else {
        out.push(mt | 27);
        out.extend_from_slice(&val.to_be_bytes());
    }
}
