//! Strict DRISL-CBOR binary decoder and multi-item stream reader.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::cbor::{DrislValue, MAX_CBOR_CONTAINER_LEN, MAX_CBOR_DEPTH, drisl_key_cmp};
use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};

/// Decodes a single canonical DRISL-CBOR item, rejecting trailing bytes.
pub fn from_drisl_cbor(bytes: &[u8]) -> Result<DrislValue> {
    let (val, rest) = decode_drisl_stream_item(bytes)?;
    if !rest.is_empty() {
        return Err(AtprotoError::TrailingBytes);
    }
    Ok(val)
}

/// Decodes one canonical DRISL-CBOR item from the start of `bytes`, returning `(value, remaining)`.
///
/// Used for multi-item binary WebSocket frames (e.g., 2-item `subscribeRepos` frames).
pub fn decode_drisl_stream_item(bytes: &[u8]) -> Result<(DrislValue, &[u8])> {
    if bytes.is_empty() {
        return Err(AtprotoError::Cbor("unexpected empty CBOR input".to_owned()));
    }
    let mut cursor = Cursor::new(bytes);
    let value = decode_value(&mut cursor, 0)?;
    Ok((value, cursor.remaining()))
}

/// Decodes all back-to-back canonical DRISL-CBOR items in a non-empty buffer.
pub fn decode_drisl_all(bytes: &[u8]) -> Result<Vec<DrislValue>> {
    if bytes.is_empty() {
        return Err(AtprotoError::Cbor("unexpected empty CBOR stream".to_owned()));
    }
    let mut items = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (item, next) = decode_drisl_stream_item(rest)?;
        items.push(item);
        rest = next;
    }
    Ok(items)
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    fn remaining_len(&self) -> usize {
        self.data.len() - self.pos
    }

    fn read_u8(&mut self) -> Result<u8> {
        if self.pos >= self.data.len() {
            return Err(AtprotoError::Cbor("unexpected EOF in CBOR stream".to_owned()));
        }
        let b = self.data[self.pos];
        self.pos += 1;
        Ok(b)
    }

    fn read_exact(&mut self, len: usize) -> Result<&'a [u8]> {
        if len > self.remaining_len() {
            return Err(AtprotoError::Cbor(format!(
                "unexpected EOF: need {len} bytes, only {} remaining",
                self.remaining_len()
            )));
        }
        let start = self.pos;
        self.pos += len;
        Ok(&self.data[start..self.pos])
    }

    fn read_head(&mut self) -> Result<(u8, u8, u64)> {
        let ib = self.read_u8()?;
        let major = ib >> 5;
        let ai = ib & 0x1F;
        if major == 7 {
            return Ok((major, ai, u64::from(ai)));
        }
        let val = match ai {
            0..=23 => u64::from(ai),
            24 => {
                let v = u64::from(self.read_u8()?);
                if v < 24 {
                    return Err(AtprotoError::NonCanonicalCbor(
                        "non-minimal 1-byte integer/length encoding".to_owned(),
                    ));
                }
                v
            }
            25 => {
                let slice = self.read_exact(2)?;
                let v = u64::from(u16::from_be_bytes([slice[0], slice[1]]));
                if v <= 0xFF {
                    return Err(AtprotoError::NonCanonicalCbor(
                        "non-minimal 2-byte integer/length encoding".to_owned(),
                    ));
                }
                v
            }
            26 => {
                let slice = self.read_exact(4)?;
                let v = u64::from(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]));
                if v <= 0xFFFF {
                    return Err(AtprotoError::NonCanonicalCbor(
                        "non-minimal 4-byte integer/length encoding".to_owned(),
                    ));
                }
                v
            }
            27 => {
                let slice = self.read_exact(8)?;
                let v = u64::from_be_bytes([
                    slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
                ]);
                if v <= 0xFFFF_FFFF {
                    return Err(AtprotoError::NonCanonicalCbor(
                        "non-minimal 8-byte integer/length encoding".to_owned(),
                    ));
                }
                v
            }
            31 => {
                return Err(AtprotoError::NonCanonicalCbor(
                    "indefinite-length CBOR items are forbidden in DRISL".to_owned(),
                ));
            }
            _ => {
                return Err(AtprotoError::Cbor(format!(
                    "malformed CBOR additional info {ai}"
                )));
            }
        };
        Ok((major, ai, val))
    }
}

fn decode_value(cursor: &mut Cursor<'_>, depth: usize) -> Result<DrislValue> {
    if depth > MAX_CBOR_DEPTH {
        return Err(AtprotoError::DepthLimitExceeded);
    }

    let (major, ai, val) = cursor.read_head()?;
    match major {
        0 => {
            if val > i64::MAX as u64 {
                return Err(AtprotoError::IntegerOutOfRange);
            }
            Ok(DrislValue::Integer(val as i64))
        }
        1 => {
            if val > i64::MAX as u64 {
                return Err(AtprotoError::IntegerOutOfRange);
            }
            Ok(DrislValue::Integer((-1i64).wrapping_sub(val as i64)))
        }
        2 => {
            let len = checked_len(val, cursor.remaining_len())?;
            let slice = cursor.read_exact(len)?;
            Ok(DrislValue::Bytes(slice.to_vec()))
        }
        3 => {
            let len = checked_len(val, cursor.remaining_len())?;
            let slice = cursor.read_exact(len)?;
            let s = std::str::from_utf8(slice)
                .map_err(|e| AtprotoError::Cbor(format!("invalid UTF-8 text string: {e}")))?;
            Ok(DrislValue::String(s.to_owned()))
        }
        4 => {
            let len = checked_container_len(val, cursor.remaining_len())?;
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                items.push(decode_value(cursor, depth + 1)?);
            }
            Ok(DrislValue::Array(items))
        }
        5 => {
            let len = checked_container_len(val, cursor.remaining_len() / 2)?;
            let mut map = BTreeMap::new();
            let mut prev_key: Option<String> = None;
            for _ in 0..len {
                let key = decode_map_key(cursor)?;
                if let Some(prev) = &prev_key {
                    match drisl_key_cmp(prev, &key) {
                        Ordering::Less => {}
                        Ordering::Equal => {
                            return Err(AtprotoError::NonCanonicalCbor(format!(
                                "duplicate CBOR map key '{key}'"
                            )));
                        }
                        Ordering::Greater => {
                            return Err(AtprotoError::NonCanonicalCbor(format!(
                                "non-canonical CBOR map key order: '{prev}' followed by '{key}'"
                            )));
                        }
                    }
                }
                let v = decode_value(cursor, depth + 1)?;
                prev_key = Some(key.clone());
                map.insert(key, v);
            }
            Ok(DrislValue::Map(map))
        }
        6 => {
            if val != 42 {
                return Err(AtprotoError::Cbor(format!(
                    "unsupported CBOR tag {val} (only Tag 42 CID links are allowed in DRISL)"
                )));
            }
            let (inner_major, _, inner_len) = cursor.read_head()?;
            if inner_major != 2 {
                return Err(AtprotoError::Cbor(
                    "CBOR Tag 42 must wrap a byte string".to_owned(),
                ));
            }
            let byte_len = checked_len(inner_len, cursor.remaining_len())?;
            let payload = cursor.read_exact(byte_len)?;
            if payload.is_empty() || payload[0] != 0x00 {
                return Err(AtprotoError::Cid(
                    "CBOR Tag 42 CID payload must start with 0x00 multibase identity prefix"
                        .to_owned(),
                ));
            }
            let cid = CidV1::from_bytes(&payload[1..])?;
            Ok(DrislValue::Link(cid))
        }
        7 => match ai {
            20 => Ok(DrislValue::Bool(false)),
            21 => Ok(DrislValue::Bool(true)),
            22 => Ok(DrislValue::Null),
            25 | 26 | 27 => Err(AtprotoError::FloatsNotAllowed),
            23 => Err(AtprotoError::Cbor(
                "CBOR 'undefined' (0xF7) is forbidden in DRISL".to_owned(),
            )),
            24 => Err(AtprotoError::Cbor(
                "1-byte CBOR simple values (0xF8) are forbidden in DRISL".to_owned(),
            )),
            31 => Err(AtprotoError::NonCanonicalCbor(
                "unexpected CBOR break code (0xFF)".to_owned(),
            )),
            other => Err(AtprotoError::Cbor(format!(
                "unsupported CBOR major-7 simple value {other}"
            ))),
        },
        _ => unreachable!("3-bit CBOR major type"),
    }
}

fn decode_map_key(cursor: &mut Cursor<'_>) -> Result<String> {
    let (major, _, val) = cursor.read_head()?;
    if major != 3 {
        return Err(AtprotoError::Cbor(
            "DRISL-CBOR map keys must be UTF-8 text strings".to_owned(),
        ));
    }
    let len = checked_len(val, cursor.remaining_len())?;
    let slice = cursor.read_exact(len)?;
    std::str::from_utf8(slice)
        .map(str::to_owned)
        .map_err(|e| AtprotoError::Cbor(format!("invalid UTF-8 map key: {e}")))
}

fn checked_len(val: u64, remaining: usize) -> Result<usize> {
    let len = usize::try_from(val)
        .map_err(|_| AtprotoError::Cbor("CBOR item length overflows usize".to_owned()))?;
    if len > remaining {
        return Err(AtprotoError::Cbor(format!(
            "CBOR length {len} exceeds remaining buffer size {remaining}"
        )));
    }
    Ok(len)
}

fn checked_container_len(val: u64, max_possible: usize) -> Result<usize> {
    let len = usize::try_from(val)
        .map_err(|_| AtprotoError::Cbor("CBOR container length overflows usize".to_owned()))?;
    if len > MAX_CBOR_CONTAINER_LEN {
        return Err(AtprotoError::Cbor(format!(
            "CBOR container length {len} exceeds DoS limit {MAX_CBOR_CONTAINER_LEN}"
        )));
    }
    if len > max_possible {
        return Err(AtprotoError::Cbor(format!(
            "CBOR container length {len} exceeds remaining input capacity {max_possible}"
        )));
    }
    Ok(len)
}
