//! Typed AT Protocol, Bluesky, Ozone & First-Class AI Bot Lexicon schemas (`BSKY-F05`).

pub mod app_bsky;
pub mod com_atproto;
pub mod fabushi_bot;
pub mod tools_ozone;

use serde::{Deserialize, Serialize};

use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};
use crate::repo::BlobRef;
use crate::richtext::validate_text_limits;

pub use com_atproto::repo::StrongRef;

/// Trait implemented by all validated typed Lexicon records, inputs, and objects.
pub trait Validate {
    /// Validates all canonical ATProto / Bluesky Lexicon constraints on this value.
    fn validate(&self) -> Result<()>;
}

/// Standard ATProto XRPC JSON error envelope (`{"error": "...", "message": "..."}`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct XrpcErrorBody {
    pub error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl XrpcErrorBody {
    /// Creates an `XrpcErrorBody` with an error code and optional message.
    pub fn new(error: impl Into<String>, message: Option<String>) -> Self {
        Self {
            error: error.into(),
            message,
        }
    }
}

/// Serde adapter encoding `Vec<CidV1>` as plain base32lower strings.
pub mod vec_cid_as_string {
    use std::str::FromStr;

    use serde::ser::SerializeSeq;
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::cid::CidV1;

    pub fn serialize<S: Serializer>(
        cids: &[CidV1],
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(cids.len()))?;
        for cid in cids {
            seq.serialize_element(&cid.to_string())?;
        }
        seq.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Vec<CidV1>, D::Error> {
        let raw = Vec::<String>::deserialize(deserializer)?;
        raw.into_iter()
            .map(|s| CidV1::from_str(&s).map_err(serde::de::Error::custom))
            .collect()
    }
}

/// Serializes any Lexicon record struct to `serde_json::Value` and injects `"$type": collection`.
pub fn record_to_json_value<T: Serialize>(collection: &str, record: &T) -> Result<serde_json::Value> {
    let mut val = serde_json::to_value(record)
        .map_err(|e| AtprotoError::Json(format!("failed to serialize {collection}: {e}")))?;
    let Some(obj) = val.as_object_mut() else {
        return Err(AtprotoError::Json(format!(
            "record {collection} did not serialize to a JSON object"
        )));
    };
    obj.insert(
        "$type".to_owned(),
        serde_json::Value::String(collection.to_owned()),
    );
    Ok(val)
}

/// Validates a non-empty RFC 3986-style URI string within `max_bytes`.
pub(crate) fn validate_uri_str(schema: &'static str, field: &str, uri: &str, max_bytes: usize) -> Result<()> {
    if uri.is_empty() || uri.len() > max_bytes {
        return Err(AtprotoError::lexicon(
            schema,
            format!("{field} length {} must be in 1..={max_bytes}", uri.len()),
        ));
    }
    if !uri.is_ascii() || uri.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()) {
        return Err(AtprotoError::lexicon(
            schema,
            format!("{field} must be ASCII without whitespace or control characters"),
        ));
    }
    let Some(colon) = uri.find(':') else {
        return Err(AtprotoError::lexicon(
            schema,
            format!("{field} must include a URI scheme"),
        ));
    };
    let scheme = &uri[..colon];
    if scheme.is_empty()
        || !scheme.as_bytes()[0].is_ascii_alphabetic()
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return Err(AtprotoError::lexicon(
            schema,
            format!("{field} has invalid URI scheme '{scheme}'"),
        ));
    }
    Ok(())
}

/// Validates an optional text field against UTF-8 byte and UAX #29 grapheme limits.
pub(crate) fn validate_opt_text(
    schema: &'static str,
    field: &str,
    value: Option<&str>,
    max_bytes: usize,
    max_graphemes: usize,
) -> Result<()> {
    if let Some(s) = value {
        validate_text_limits(s, max_bytes, max_graphemes)
            .map_err(|e| AtprotoError::lexicon(schema, format!("{field}: {e}")))?;
    }
    Ok(())
}

/// Validates a required non-empty text field against UTF-8 byte and UAX #29 grapheme limits.
pub(crate) fn validate_req_text(
    schema: &'static str,
    field: &str,
    value: &str,
    max_bytes: usize,
    max_graphemes: usize,
) -> Result<()> {
    if value.is_empty() {
        return Err(AtprotoError::lexicon(
            schema,
            format!("{field} must not be empty"),
        ));
    }
    validate_text_limits(value, max_bytes, max_graphemes)
        .map_err(|e| AtprotoError::lexicon(schema, format!("{field}: {e}")))
}

/// Validates a `BlobRef`'s maximum byte size and allowed MIME prefix/list.
pub(crate) fn validate_blob(
    schema: &'static str,
    field: &str,
    blob: &BlobRef,
    max_size: u64,
    allowed_mimes: &[&str],
) -> Result<()> {
    if blob.size > max_size {
        return Err(AtprotoError::lexicon(
            schema,
            format!("{field} blob size {} exceeds max {max_size} bytes", blob.size),
        ));
    }
    if !allowed_mimes.is_empty() {
        let mime = blob.mime_type.as_str();
        let matched = allowed_mimes.iter().any(|pattern| {
            if let Some(prefix) = pattern.strip_suffix('*') {
                mime.starts_with(prefix)
            } else {
                mime == *pattern
            }
        });
        if !matched {
            return Err(AtprotoError::lexicon(
                schema,
                format!(
                    "{field} blob mimeType '{mime}' is not allowed (expected one of {allowed_mimes:?})"
                ),
            ));
        }
    }
    Ok(())
}

/// Helper to validate `CidV1` string-or-link usage inside lexicon types (re-exported for convenience).
pub fn is_valid_cid_str(s: &str) -> bool {
    s.parse::<CidV1>().is_ok()
}
