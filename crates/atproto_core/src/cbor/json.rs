//! ATProto Data Model <-> JSON bridge (`$link`, `$bytes`, integer-like floats, explicit `null`).

use std::collections::BTreeMap;
use std::str::FromStr;

use base64::engine::general_purpose::{STANDARD_NO_PAD, GeneralPurpose, GeneralPurposeConfig};
use base64::engine::DecodePaddingMode;
use base64::{Engine, alphabet};
use serde_json::{Map as JsonMap, Number as JsonNumber, Value as JsonValue};

use crate::cbor::{DrislValue, MAX_CBOR_DEPTH};
use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};

const MAX_SAFE_INT_F64: f64 = 9_007_199_254_740_991.0; // 2^53 - 1

const ATPROTO_BASE64_DECODER: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(false),
);

/// Encodes bytes as standard unpadded RFC 4648 base64 for ATProto JSON `$bytes`.
pub fn encode_atproto_base64(bytes: &[u8]) -> String {
    STANDARD_NO_PAD.encode(bytes)
}

/// Decodes ATProto JSON `$bytes` standard RFC 4648 base64 (indifferent padding, forbids URL-safe chars).
pub fn decode_atproto_base64(input: &str) -> Result<Vec<u8>> {
    ATPROTO_BASE64_DECODER
        .decode(input.as_bytes())
        .map_err(|e| AtprotoError::Json(format!("invalid ATProto $bytes base64: {e}")))
}

/// Converts a `DrislValue` into ATProto JSON representation (`{"$link": ...}`, `{"$bytes": ...}`).
pub fn to_atproto_json(value: &DrislValue) -> JsonValue {
    match value {
        DrislValue::Null => JsonValue::Null,
        DrislValue::Bool(b) => JsonValue::Bool(*b),
        DrislValue::Integer(n) => JsonValue::Number(JsonNumber::from(*n)),
        DrislValue::Bytes(bytes) => {
            let mut obj = JsonMap::with_capacity(1);
            obj.insert("$bytes".to_owned(), JsonValue::String(encode_atproto_base64(bytes)));
            JsonValue::Object(obj)
        }
        DrislValue::String(s) => JsonValue::String(s.clone()),
        DrislValue::Link(cid) => {
            let mut obj = JsonMap::with_capacity(1);
            obj.insert("$link".to_owned(), JsonValue::String(cid.to_string()));
            JsonValue::Object(obj)
        }
        DrislValue::Array(items) => JsonValue::Array(items.iter().map(to_atproto_json).collect()),
        DrislValue::Map(map) => {
            let mut obj = JsonMap::with_capacity(map.len());
            for (k, v) in map {
                obj.insert(k.clone(), to_atproto_json(v));
            }
            JsonValue::Object(obj)
        }
    }
}

/// Parses an ATProto JSON value into a validated `DrislValue`.
///
/// - Converts integer-like JSON floats (e.g. `123.0`) within JS safe integer bounds to `Integer`.
/// - Rejects non-integer floats with `AtprotoError::FloatsNotAllowed`.
/// - Strictly validates `$link`, `$bytes`, non-empty `$type`, and `$type == "blob"` shapes.
/// - Preserves explicit `null` fields distinct from omitted fields.
pub fn from_atproto_json(value: &JsonValue) -> Result<DrislValue> {
    parse_json_value(value, 0)
}

/// Parses a top-level ATProto record/object JSON value, requiring a plain JSON object (not scalar/array/`$link`/`$bytes`).
pub fn from_atproto_json_object(value: &JsonValue) -> Result<BTreeMap<String, DrislValue>> {
    match from_atproto_json(value)? {
        DrislValue::Map(map) => Ok(map),
        _ => Err(AtprotoError::Json(
            "top-level ATProto data model value must be a plain object".to_owned(),
        )),
    }
}

fn parse_json_value(value: &JsonValue, depth: usize) -> Result<DrislValue> {
    if depth > MAX_CBOR_DEPTH {
        return Err(AtprotoError::DepthLimitExceeded);
    }
    match value {
        JsonValue::Null => Ok(DrislValue::Null),
        JsonValue::Bool(b) => Ok(DrislValue::Bool(*b)),
        JsonValue::Number(num) => parse_json_number(num),
        JsonValue::String(s) => Ok(DrislValue::String(s.clone())),
        JsonValue::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(parse_json_value(item, depth + 1)?);
            }
            Ok(DrislValue::Array(out))
        }
        JsonValue::Object(obj) => parse_json_object(obj, depth),
    }
}

fn parse_json_number(num: &JsonNumber) -> Result<DrislValue> {
    if let Some(i) = num.as_i64() {
        return Ok(DrislValue::Integer(i));
    }
    if let Some(u) = num.as_u64() {
        return i64::try_from(u)
            .map(DrislValue::Integer)
            .map_err(|_| AtprotoError::IntegerOutOfRange);
    }
    if let Some(f) = num.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && (-MAX_SAFE_INT_F64..=MAX_SAFE_INT_F64).contains(&f)
        {
            return Ok(DrislValue::Integer(f as i64));
        }
        return Err(AtprotoError::FloatsNotAllowed);
    }
    Err(AtprotoError::FloatsNotAllowed)
}

fn parse_json_object(obj: &JsonMap<String, JsonValue>, depth: usize) -> Result<DrislValue> {
    if let Some(link_val) = obj.get("$link") {
        if obj.len() != 1 {
            return Err(AtprotoError::Json(
                "$link object must not contain extra fields".to_owned(),
            ));
        }
        let cid_str = link_val
            .as_str()
            .ok_or_else(|| AtprotoError::Json("$link value must be a string".to_owned()))?;
        let cid = CidV1::from_str(cid_str)?;
        return Ok(DrislValue::Link(cid));
    }

    if let Some(bytes_val) = obj.get("$bytes") {
        if obj.len() != 1 {
            return Err(AtprotoError::Json(
                "$bytes object must not contain extra fields".to_owned(),
            ));
        }
        let b64 = bytes_val
            .as_str()
            .ok_or_else(|| AtprotoError::Json("$bytes value must be a string".to_owned()))?;
        let decoded = decode_atproto_base64(b64)?;
        return Ok(DrislValue::Bytes(decoded));
    }

    if let Some(type_val) = obj.get("$type") {
        let type_str = type_val
            .as_str()
            .ok_or_else(|| AtprotoError::Json("$type field must be a string".to_owned()))?;
        if type_str.is_empty() {
            return Err(AtprotoError::Json(
                "$type field must not be empty".to_owned(),
            ));
        }
        if type_str == "blob" {
            return parse_blob_json_object(obj, depth);
        }
    }

    let mut out = BTreeMap::new();
    for (k, v) in obj {
        out.insert(k.clone(), parse_json_value(v, depth + 1)?);
    }
    Ok(DrislValue::Map(out))
}

fn parse_blob_json_object(obj: &JsonMap<String, JsonValue>, depth: usize) -> Result<DrislValue> {
    if obj.len() != 4 {
        return Err(AtprotoError::Blob(
            "blob object must contain exactly '$type', 'ref', 'mimeType', and 'size'".to_owned(),
        ));
    }
    let ref_val = obj
        .get("ref")
        .ok_or_else(|| AtprotoError::Blob("blob missing required 'ref' field".to_owned()))?;
    let parsed_ref = parse_json_value(ref_val, depth + 1)?;
    if !matches!(parsed_ref, DrislValue::Link(_)) {
        return Err(AtprotoError::Blob(
            "blob 'ref' field must be a valid $link CIDv1".to_owned(),
        ));
    }

    let mime_val = obj
        .get("mimeType")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| AtprotoError::Blob("blob 'mimeType' must be a string".to_owned()))?;
    if mime_val.is_empty() {
        return Err(AtprotoError::Blob(
            "blob 'mimeType' must not be empty".to_owned(),
        ));
    }

    let size_val = obj
        .get("size")
        .ok_or_else(|| AtprotoError::Blob("blob missing required 'size' field".to_owned()))?;
    let parsed_size = match size_val {
        JsonValue::Number(n) => match parse_json_number(n)? {
            DrislValue::Integer(sz) if sz >= 0 => DrislValue::Integer(sz),
            _ => {
                return Err(AtprotoError::Blob(
                    "blob 'size' must be a non-negative integer".to_owned(),
                ));
            }
        },
        _ => {
            return Err(AtprotoError::Blob(
                "blob 'size' must be a non-negative integer".to_owned(),
            ));
        }
    };

    let mut map = BTreeMap::new();
    map.insert("$type".to_owned(), DrislValue::String("blob".to_owned()));
    map.insert("ref".to_owned(), parsed_ref);
    map.insert("mimeType".to_owned(), DrislValue::String(mime_val.to_owned()));
    map.insert("size".to_owned(), parsed_size);
    Ok(DrislValue::Map(map))
}
