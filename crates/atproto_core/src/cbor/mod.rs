//! Pure-Rust DRISL-CBOR Data Model, Codec, JSON Bridge & Serde Adapter (`BSKY-F02`).

pub mod decode;
pub mod encode;
pub mod json;
pub mod serde_de;
pub mod serde_ser;

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::cid::CidV1;

pub use decode::{decode_drisl_all, decode_drisl_stream_item, from_drisl_cbor};
pub use encode::to_drisl_cbor;
pub use json::{
    decode_atproto_base64, encode_atproto_base64, from_atproto_json, from_atproto_json_object,
    to_atproto_json,
};
pub use serde_de::{DrislDeserializer, from_drisl_cbor_serde, from_drisl_value};
pub use serde_ser::{DrislSerializer, to_drisl_cbor_serde, to_drisl_value};

/// Maximum permitted nesting depth for DRISL-CBOR and ATProto JSON decoding.
pub const MAX_CBOR_DEPTH: usize = 64;

/// Maximum permitted single CBOR array/map element count (DoS bound).
pub const MAX_CBOR_CONTAINER_LEN: usize = 131_072;

/// ATProto Data Model value (strictly float-free, supporting binary bytes and Tag 42 CID links).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DrislValue {
    Null,
    Bool(bool),
    Integer(i64),
    Bytes(Vec<u8>),
    String(String),
    Link(CidV1),
    Array(Vec<DrislValue>),
    Map(BTreeMap<String, DrislValue>),
}

/// Deterministic RFC 8949 / DRISL map-key comparator:
/// shortest UTF-8 byte length first, then lexicographical UTF-8 byte order.
#[inline]
pub fn drisl_key_cmp(a: &str, b: &str) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.as_bytes().cmp(b.as_bytes()))
}

/// Byte buffer wrapper that serializes as CBOR Major 2 bytes in DRISL-CBOR
/// and as `{"$bytes": "<unpadded-std-base64>"}` in ATProto JSON.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AtBytes(pub Vec<u8>);

impl AtBytes {
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl From<Vec<u8>> for AtBytes {
    fn from(value: Vec<u8>) -> Self {
        Self(value)
    }
}

impl From<&[u8]> for AtBytes {
    fn from(value: &[u8]) -> Self {
        Self(value.to_vec())
    }
}

impl AsRef<[u8]> for AtBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Serialize for AtBytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        bytes_serde::serialize(&self.0, serializer)
    }
}

impl<'de> Deserialize<'de> for AtBytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        bytes_serde::deserialize(deserializer).map(Self)
    }
}

/// Serde adapter for `Vec<u8>` fields representing ATProto `bytes` (`$bytes` in JSON, Major 2 in CBOR).
pub mod bytes_serde {
    use super::*;

    pub fn serialize<S: Serializer>(
        bytes: &[u8],
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            let mut map = serializer.serialize_map(Some(1))?;
            map.serialize_entry("$bytes", &encode_atproto_base64(bytes))?;
            map.end()
        } else {
            serializer.serialize_bytes(bytes)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Vec<u8>, D::Error> {
        if deserializer.is_human_readable() {
            deserializer.deserialize_map(AtBytesMapVisitor)
        } else {
            deserializer.deserialize_byte_buf(RawBytesVisitor)
        }
    }

    struct RawBytesVisitor;

    impl<'de> Visitor<'de> for RawBytesVisitor {
        type Value = Vec<u8>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a CBOR byte string")
        }

        fn visit_bytes<E: de::Error>(self, v: &[u8]) -> std::result::Result<Self::Value, E> {
            Ok(v.to_vec())
        }

        fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> std::result::Result<Self::Value, E> {
            Ok(v)
        }
    }

    struct AtBytesMapVisitor;

    impl<'de> Visitor<'de> for AtBytesMapVisitor {
        type Value = Vec<u8>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an ATProto $bytes object {\"$bytes\": \"<base64>\"}")
        }

        fn visit_map<A: MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut b64: Option<String> = None;
            while let Some(key) = map.next_key::<String>()? {
                if key == "$bytes" {
                    if b64.is_some() {
                        return Err(de::Error::duplicate_field("$bytes"));
                    }
                    b64 = Some(map.next_value()?);
                } else {
                    return Err(de::Error::custom(format!(
                        "unexpected extra field '{key}' in $bytes object"
                    )));
                }
            }
            let raw = b64.ok_or_else(|| de::Error::missing_field("$bytes"))?;
            decode_atproto_base64(&raw).map_err(de::Error::custom)
        }
    }
}
