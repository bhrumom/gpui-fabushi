//! ATProto `BlobRef` (`$type: "blob"`) and read-only `LegacyBlobRef` compatibility types.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::cbor::DrislValue;
use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};

/// Modern ATProto Blob Reference (`{"$type": "blob", "ref": {"$link": "<cid>"}, "mimeType": "...", "size": <u64>}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobRef {
    pub ref_cid: CidV1,
    pub mime_type: String,
    pub size: u64,
}

impl BlobRef {
    /// Creates a validated `BlobRef` (`size == 0` is permitted; `mime_type` must be non-empty).
    pub fn new(ref_cid: CidV1, mime_type: impl Into<String>, size: u64) -> Result<Self> {
        let mime_type = mime_type.into();
        if mime_type.is_empty() {
            return Err(AtprotoError::Blob(
                "blob 'mimeType' must not be empty".to_owned(),
            ));
        }
        Ok(Self {
            ref_cid,
            mime_type,
            size,
        })
    }

    /// Computes a `BlobRef` from raw blob bytes using a blessed `raw` (`0x55`) SHA-256 CIDv1.
    pub fn from_bytes(data: &[u8], mime_type: impl Into<String>) -> Result<Self> {
        let cid = CidV1::cid_for_raw(data);
        Self::new(cid, mime_type, data.len() as u64)
    }

    /// Converts this `BlobRef` into its canonical 4-key `DrislValue::Map`.
    pub fn to_drisl_value(&self) -> DrislValue {
        let mut map = BTreeMap::new();
        map.insert("$type".to_owned(), DrislValue::String("blob".to_owned()));
        map.insert("ref".to_owned(), DrislValue::Link(self.ref_cid));
        map.insert(
            "mimeType".to_owned(),
            DrislValue::String(self.mime_type.clone()),
        );
        map.insert("size".to_owned(), DrislValue::Integer(self.size as i64));
        DrislValue::Map(map)
    }

    /// Parses a strict 4-key modern `BlobRef` from a `DrislValue`.
    pub fn from_drisl_value(val: &DrislValue) -> Result<Self> {
        let DrislValue::Map(map) = val else {
            return Err(AtprotoError::Blob("blob must be a map".to_owned()));
        };
        if map.len() != 4 {
            return Err(AtprotoError::Blob(
                "blob must contain exact keys '$type', 'ref', 'mimeType', 'size'".to_owned(),
            ));
        }
        match map.get("$type") {
            Some(DrislValue::String(t)) if t == "blob" => {}
            _ => {
                return Err(AtprotoError::Blob(
                    "blob '$type' must equal \"blob\"".to_owned(),
                ));
            }
        }
        let Some(DrislValue::Link(ref_cid)) = map.get("ref") else {
            return Err(AtprotoError::Blob(
                "blob 'ref' must be a valid Tag-42 CID link".to_owned(),
            ));
        };
        let Some(DrislValue::String(mime_type)) = map.get("mimeType") else {
            return Err(AtprotoError::Blob(
                "blob 'mimeType' must be a string".to_owned(),
            ));
        };
        let Some(DrislValue::Integer(size)) = map.get("size") else {
            return Err(AtprotoError::Blob(
                "blob 'size' must be an integer".to_owned(),
            ));
        };
        if *size < 0 {
            return Err(AtprotoError::Blob(
                "blob 'size' must be non-negative".to_owned(),
            ));
        }
        Self::new(*ref_cid, mime_type.clone(), *size as u64)
    }
}

impl Serialize for BlobRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(4))?;
        map.serialize_entry("$type", "blob")?;
        map.serialize_entry("ref", &self.ref_cid)?;
        map.serialize_entry("mimeType", &self.mime_type)?;
        map.serialize_entry("size", &self.size)?;
        map.end()
    }
}

impl<'de> Deserialize<'de> for BlobRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer.deserialize_map(BlobRefVisitor)
    }
}

struct BlobRefVisitor;

impl<'de> Visitor<'de> for BlobRefVisitor {
    type Value = BlobRef;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an ATProto BlobRef map with exact keys $type, ref, mimeType, size")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
        let mut type_tag: Option<String> = None;
        let mut ref_cid: Option<CidV1> = None;
        let mut mime_type: Option<String> = None;
        let mut size: Option<u64> = None;

        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "$type" => {
                    if type_tag.is_some() {
                        return Err(de::Error::duplicate_field("$type"));
                    }
                    type_tag = Some(map.next_value()?);
                }
                "ref" => {
                    if ref_cid.is_some() {
                        return Err(de::Error::duplicate_field("ref"));
                    }
                    ref_cid = Some(map.next_value()?);
                }
                "mimeType" => {
                    if mime_type.is_some() {
                        return Err(de::Error::duplicate_field("mimeType"));
                    }
                    mime_type = Some(map.next_value()?);
                }
                "size" => {
                    if size.is_some() {
                        return Err(de::Error::duplicate_field("size"));
                    }
                    size = Some(map.next_value()?);
                }
                other => {
                    return Err(de::Error::custom(format!(
                        "unexpected extra field '{other}' in BlobRef"
                    )));
                }
            }
        }

        if type_tag.as_deref() != Some("blob") {
            return Err(de::Error::custom("BlobRef '$type' must equal \"blob\""));
        }
        let cid = ref_cid.ok_or_else(|| de::Error::missing_field("ref"))?;
        let mime = mime_type.ok_or_else(|| de::Error::missing_field("mimeType"))?;
        let sz = size.ok_or_else(|| de::Error::missing_field("size"))?;
        BlobRef::new(cid, mime, sz).map_err(de::Error::custom)
    }
}

/// Read-only representation of historical ATProto legacy blobs (`{"cid": "<str>", "mimeType": "<str>"}`).
///
/// New records MUST always be written using [`BlobRef`]; `LegacyBlobRef` is read-only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyBlobRef {
    pub cid: CidV1,
    pub mime_type: String,
}

impl LegacyBlobRef {
    /// Parses a read-only 2-key legacy blob reference from a `DrislValue`.
    pub fn from_drisl_value(val: &DrislValue) -> Result<Self> {
        let DrislValue::Map(map) = val else {
            return Err(AtprotoError::Blob("legacy blob must be a map".to_owned()));
        };
        if map.len() != 2 {
            return Err(AtprotoError::Blob(
                "legacy blob must contain exact keys 'cid' and 'mimeType'".to_owned(),
            ));
        }
        let Some(DrislValue::String(cid_str)) = map.get("cid") else {
            return Err(AtprotoError::Blob(
                "legacy blob 'cid' must be a string".to_owned(),
            ));
        };
        let cid = CidV1::from_str(cid_str)?;
        let Some(DrislValue::String(mime_type)) = map.get("mimeType") else {
            return Err(AtprotoError::Blob(
                "legacy blob 'mimeType' must be a string".to_owned(),
            ));
        };
        if mime_type.is_empty() {
            return Err(AtprotoError::Blob(
                "legacy blob 'mimeType' must not be empty".to_owned(),
            ));
        }
        Ok(Self {
            cid,
            mime_type: mime_type.clone(),
        })
    }
}

impl<'de> Deserialize<'de> for LegacyBlobRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer.deserialize_map(LegacyBlobVisitor)
    }
}

struct LegacyBlobVisitor;

impl<'de> Visitor<'de> for LegacyBlobVisitor {
    type Value = LegacyBlobRef;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a legacy ATProto blob map with exact keys cid and mimeType")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
        let mut cid_str: Option<String> = None;
        let mut mime_type: Option<String> = None;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "cid" => {
                    if cid_str.is_some() {
                        return Err(de::Error::duplicate_field("cid"));
                    }
                    cid_str = Some(map.next_value()?);
                }
                "mimeType" => {
                    if mime_type.is_some() {
                        return Err(de::Error::duplicate_field("mimeType"));
                    }
                    mime_type = Some(map.next_value()?);
                }
                other => {
                    return Err(de::Error::custom(format!(
                        "unexpected field '{other}' in LegacyBlobRef"
                    )));
                }
            }
        }
        let cid = CidV1::from_str(&cid_str.ok_or_else(|| de::Error::missing_field("cid"))?)
            .map_err(de::Error::custom)?;
        let mime = mime_type.ok_or_else(|| de::Error::missing_field("mimeType"))?;
        if mime.is_empty() {
            return Err(de::Error::custom("legacy blob 'mimeType' must not be empty"));
        }
        Ok(LegacyBlobRef {
            cid,
            mime_type: mime,
        })
    }
}

/// Union supporting read-only parsing of either modern [`BlobRef`] or historical [`LegacyBlobRef`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobOrLegacy {
    Current(BlobRef),
    Legacy(LegacyBlobRef),
}

impl BlobOrLegacy {
    /// Parses either a modern `BlobRef` or a read-only `LegacyBlobRef` from a `DrislValue`.
    pub fn from_drisl_value(val: &DrislValue) -> Result<Self> {
        let DrislValue::Map(map) = val else {
            return Err(AtprotoError::Blob("blob value must be a map".to_owned()));
        };
        if map.contains_key("$type") {
            BlobRef::from_drisl_value(val).map(Self::Current)
        } else {
            LegacyBlobRef::from_drisl_value(val).map(Self::Legacy)
        }
    }

    pub fn cid(&self) -> CidV1 {
        match self {
            Self::Current(b) => b.ref_cid,
            Self::Legacy(l) => l.cid,
        }
    }

    pub fn mime_type(&self) -> &str {
        match self {
            Self::Current(b) => &b.mime_type,
            Self::Legacy(l) => &l.mime_type,
        }
    }

    pub fn size(&self) -> Option<u64> {
        match self {
            Self::Current(b) => Some(b.size),
            Self::Legacy(_) => None,
        }
    }

    pub fn is_legacy(&self) -> bool {
        matches!(self, Self::Legacy(_))
    }
}

impl<'de> Deserialize<'de> for BlobOrLegacy {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let val = serde_json::Value::deserialize(deserializer)?;
        let drisl = crate::cbor::from_atproto_json(&val).map_err(de::Error::custom)?;
        Self::from_drisl_value(&drisl).map_err(de::Error::custom)
    }
}
