//! Blessed DASL / ATProto CIDv1 (`dag-cbor` `0x71` & `raw` `0x55`, SHA-256, base32lower `b`).

use std::fmt;
use std::str::FromStr;
use std::sync::LazyLock;

use data_encoding::{Encoding, Specification};
use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::error::{AtprotoError, Result};

/// Internal serde newtype sentinel used by `DrislSerializer` / `DrislDeserializer` to encode CIDs as CBOR Tag 42.
pub(crate) const CID_SERDE_NEWTYPE: &str = "$__atproto_cid_v1";

/// Fixed binary length of a blessed DASL CIDv1 (`version[1] || codec[1] || hash_fn[1] || hash_len[1] || sha256[32]`).
pub const CID_V1_BYTE_LEN: usize = 36;

/// Fixed string length of a multibase `b` base32lower CIDv1 (`'b'` + 58 base32lower chars).
pub const CID_V1_STR_LEN: usize = 59;

const CID_VERSION_1: u8 = 0x01;
const MULTIHASH_SHA2_256: u8 = 0x12;
const SHA2_256_LEN: u8 = 0x20;

static BASE32_LOWER_NOPAD: LazyLock<Encoding> = LazyLock::new(|| {
    let mut spec = Specification::new();
    spec.symbols.push_str("abcdefghijklmnopqrstuvwxyz234567");
    spec.padding = None;
    spec.check_trailing_bits = true;
    spec.encoding().expect("valid base32lower specification")
});

/// Blessed ATProto / DASL CIDv1 multicodec identifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum CidCodec {
    /// Raw binary blob (`0x55`, string prefix `bafkrei...`).
    Raw = 0x55,
    /// DRISL / DAG-CBOR block (`0x71`, string prefix `bafyrei...`).
    DagCbor = 0x71,
}

impl CidCodec {
    /// Parses a blessed CIDv1 codec byte (`0x55` or `0x71`).
    pub fn from_byte(b: u8) -> Result<Self> {
        match b {
            0x55 => Ok(Self::Raw),
            0x71 => Ok(Self::DagCbor),
            other => Err(AtprotoError::Cid(format!(
                "unsupported CID codec 0x{other:02x} (expected 0x55 raw or 0x71 dag-cbor)"
            ))),
        }
    }
}

/// Blessed ATProto / DASL CIDv1 (`0x01 || (0x71 | 0x55) || 0x12 || 0x20 || sha256[32]`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CidV1 {
    codec: CidCodec,
    digest: [u8; 32],
}

impl CidV1 {
    /// Computes the blessed `dag-cbor` (`0x71`) SHA-256 CIDv1 for `bytes`.
    pub fn cid_for_dag_cbor(bytes: &[u8]) -> Self {
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        Self {
            codec: CidCodec::DagCbor,
            digest,
        }
    }

    /// Computes the blessed `raw` (`0x55`) SHA-256 CIDv1 for `bytes`.
    pub fn cid_for_raw(bytes: &[u8]) -> Self {
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        Self {
            codec: CidCodec::Raw,
            digest,
        }
    }

    /// Constructs a `CidV1` directly from its codec and 32-byte SHA-256 digest.
    pub fn from_parts(codec: CidCodec, digest: [u8; 32]) -> Self {
        Self { codec, digest }
    }

    /// Returns the CID multicodec (`Raw` or `DagCbor`).
    pub fn codec(&self) -> CidCodec {
        self.codec
    }

    /// Returns the 32-byte SHA-256 digest.
    pub fn digest(&self) -> &[u8; 32] {
        &self.digest
    }

    /// Serializes this CID to its exact 36-byte raw binary representation.
    pub fn to_bytes(&self) -> [u8; CID_V1_BYTE_LEN] {
        let mut out = [0u8; CID_V1_BYTE_LEN];
        out[0] = CID_VERSION_1;
        out[1] = self.codec as u8;
        out[2] = MULTIHASH_SHA2_256;
        out[3] = SHA2_256_LEN;
        out[4..36].copy_from_slice(&self.digest);
        out
    }

    /// Parses an exact 36-byte blessed DASL CIDv1.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != CID_V1_BYTE_LEN {
            return Err(AtprotoError::Cid(format!(
                "expected {CID_V1_BYTE_LEN}-byte CIDv1, got {} bytes",
                bytes.len()
            )));
        }
        if bytes[0] != CID_VERSION_1 {
            return Err(AtprotoError::Cid(format!(
                "unsupported CID version 0x{:02x} (expected 0x01)",
                bytes[0]
            )));
        }
        let codec = CidCodec::from_byte(bytes[1])?;
        if bytes[2] != MULTIHASH_SHA2_256 || bytes[3] != SHA2_256_LEN {
            return Err(AtprotoError::Cid(format!(
                "unsupported multihash prefix 0x{:02x} 0x{:02x} (expected SHA-256 0x12 0x20)",
                bytes[2], bytes[3]
            )));
        }
        let mut digest = [0u8; 32];
        digest.copy_from_slice(&bytes[4..36]);
        Ok(Self { codec, digest })
    }

    /// Parses a blessed 36-byte CIDv1 from the start of `bytes`, returning `(cid, 36)`.
    pub fn from_bytes_prefix(bytes: &[u8]) -> Result<(Self, usize)> {
        if bytes.len() < CID_V1_BYTE_LEN {
            return Err(AtprotoError::Cid(format!(
                "buffer too short for CIDv1: {} < {CID_V1_BYTE_LEN}",
                bytes.len()
            )));
        }
        let cid = Self::from_bytes(&bytes[..CID_V1_BYTE_LEN])?;
        Ok((cid, CID_V1_BYTE_LEN))
    }

    /// Verifies that `SHA-256(data)` matches this CID's 32-byte digest.
    pub fn verify_bytes(&self, data: &[u8]) -> bool {
        let computed: [u8; 32] = Sha256::digest(data).into();
        computed == self.digest
    }
}

impl fmt::Display for CidV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let raw = self.to_bytes();
        let encoded = BASE32_LOWER_NOPAD.encode(&raw);
        write!(f, "b{encoded}")
    }
}

impl fmt::Debug for CidV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CidV1({self})")
    }
}

impl FromStr for CidV1 {
    type Err = AtprotoError;

    fn from_str(s: &str) -> Result<Self> {
        if s.len() != CID_V1_STR_LEN {
            return Err(AtprotoError::Cid(format!(
                "expected {CID_V1_STR_LEN}-char base32lower CIDv1, got len {}",
                s.len()
            )));
        }
        let Some(b32) = s.strip_prefix('b') else {
            return Err(AtprotoError::Cid(
                "blessed CIDv1 string must use multibase 'b' (base32lower)".to_owned(),
            ));
        };
        let raw = BASE32_LOWER_NOPAD
            .decode(b32.as_bytes())
            .map_err(|e| AtprotoError::Cid(format!("invalid base32lower CIDv1: {e}")))?;
        Self::from_bytes(&raw)
    }
}

struct RawCidBytes<'a>(&'a [u8]);

impl Serialize for RawCidBytes<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_bytes(self.0)
    }
}

impl Serialize for CidV1 {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            let mut map = serializer.serialize_map(Some(1))?;
            map.serialize_entry("$link", &self.to_string())?;
            map.end()
        } else {
            let raw = self.to_bytes();
            serializer.serialize_newtype_struct(CID_SERDE_NEWTYPE, &RawCidBytes(&raw))
        }
    }
}

struct CidBytesVisitor;

impl<'de> Visitor<'de> for CidBytesVisitor {
    type Value = CidV1;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("36 raw CIDv1 bytes")
    }

    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> std::result::Result<Self::Value, E> {
        CidV1::from_bytes(v).map_err(E::custom)
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        deserializer.deserialize_bytes(self)
    }
}

struct CidLinkMapVisitor;

impl<'de> Visitor<'de> for CidLinkMapVisitor {
    type Value = CidV1;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an ATProto $link object {\"$link\": \"<cid>\"}")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
        let mut link_val: Option<String> = None;
        while let Some(key) = map.next_key::<String>()? {
            if key == "$link" {
                if link_val.is_some() {
                    return Err(de::Error::duplicate_field("$link"));
                }
                link_val = Some(map.next_value()?);
            } else {
                return Err(de::Error::custom(format!(
                    "unexpected extra field '{key}' in $link object"
                )));
            }
        }
        let s = link_val.ok_or_else(|| de::Error::missing_field("$link"))?;
        CidV1::from_str(&s).map_err(de::Error::custom)
    }
}

impl<'de> Deserialize<'de> for CidV1 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        if deserializer.is_human_readable() {
            deserializer.deserialize_map(CidLinkMapVisitor)
        } else {
            deserializer.deserialize_newtype_struct(CID_SERDE_NEWTYPE, CidBytesVisitor)
        }
    }
}

/// Serde adapter encoding `CidV1` as a plain base32lower string in both JSON and DRISL-CBOR.
pub mod cid_as_string {
    use std::str::FromStr;

    use serde::{Deserialize, Deserializer, Serializer};

    use super::CidV1;

    pub fn serialize<S: Serializer>(
        cid: &CidV1,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&cid.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<CidV1, D::Error> {
        let s = String::deserialize(deserializer)?;
        CidV1::from_str(&s).map_err(serde::de::Error::custom)
    }
}

/// Serde adapter encoding `Option<CidV1>` as a plain base32lower string when present.
pub mod opt_cid_as_string {
    use std::str::FromStr;

    use serde::{Deserialize, Deserializer, Serializer};

    use super::CidV1;

    pub fn serialize<S: Serializer>(
        cid: &Option<CidV1>,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match cid {
            Some(c) => serializer.serialize_some(&c.to_string()),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Option<CidV1>, D::Error> {
        let opt = Option::<String>::deserialize(deserializer)?;
        match opt {
            None => Ok(None),
            Some(s) if s.is_empty() => Ok(None),
            Some(s) => CidV1::from_str(&s).map(Some).map_err(serde::de::Error::custom),
        }
    }
}
