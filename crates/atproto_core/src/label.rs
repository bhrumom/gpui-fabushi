//! ATProto Signed Labels (`UnsignedLabel` & `SignedLabel`) DRISL-CBOR canonicalization & verification.

use std::collections::BTreeMap;
use std::str::FromStr;

use serde_json::Value as JsonValue;

use crate::cbor::{DrislValue, from_atproto_json, from_drisl_cbor, to_atproto_json, to_drisl_cbor};
use crate::cid::CidV1;
use crate::crypto::{SigningKey, VerifyingKey};
use crate::error::{AtprotoError, Result};
use crate::syntax::{Datetime, Did, DidDocument};

/// Required label schema version (`1`).
pub const LABEL_VERSION_V1: u64 = 1;

/// Maximum UTF-8 byte length of a label value (`val`).
pub const MAX_LABEL_VAL_LEN: usize = 128;

/// Unsigned ATProto label payload ready for canonical DRISL-CBOR serialization and signing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsignedLabel {
    /// Label schema version (always `1`).
    pub ver: u64,
    /// DID of the labeler issuing this label.
    pub src: Did,
    /// Subject URI (`at://...`, `did:...`, or `https://...`).
    pub uri: String,
    /// Optional CID of the specific record version being labeled (plain base32 string on wire).
    pub cid: Option<CidV1>,
    /// Short label value identifier (`1..=128` UTF-8 bytes, e.g. `"porn"`, `"bot"`, `"bladerunner"`).
    pub val: String,
    /// Whether this label negates an earlier label (`true` serialized; `false` omitted!).
    pub neg: bool,
    /// Creation timestamp (RFC 3339).
    pub cts: Datetime,
    /// Optional expiration timestamp (RFC 3339).
    pub exp: Option<Datetime>,
}

impl UnsignedLabel {
    /// Constructs a new `ver = 1` unsigned label.
    pub fn new(src: Did, uri: impl Into<String>, val: impl Into<String>, cts: Datetime) -> Self {
        Self {
            ver: LABEL_VERSION_V1,
            src,
            uri: uri.into(),
            cid: None,
            val: val.into(),
            neg: false,
            cts,
            exp: None,
        }
    }

    /// Validates canonical label constraints (`ver == 1`, non-empty `uri`, `1..=128`B `val`).
    pub fn validate(&self) -> Result<()> {
        if self.ver != LABEL_VERSION_V1 {
            return Err(AtprotoError::Label(format!(
                "unsupported label version {} (expected {LABEL_VERSION_V1})",
                self.ver
            )));
        }
        if self.uri.is_empty() {
            return Err(AtprotoError::Label("label 'uri' must not be empty".to_owned()));
        }
        if self.val.is_empty() || self.val.len() > MAX_LABEL_VAL_LEN {
            return Err(AtprotoError::Label(format!(
                "label 'val' length {} must be in 1..={MAX_LABEL_VAL_LEN} UTF-8 bytes",
                self.val.len()
            )));
        }
        Ok(())
    }

    /// Builds the canonical unsigned `DrislValue::Map` for signing/verification:
    /// - Strips `$type` and `sig`
    /// - Includes `ver: 1`
    /// - Omits `neg` when `false` (only serializes `"neg": true`)
    /// - Omits `cid` and `exp` when `None`
    pub fn to_canonical_drisl_map(&self) -> Result<BTreeMap<String, DrislValue>> {
        self.validate()?;
        let mut map = BTreeMap::new();
        map.insert("ver".to_owned(), DrislValue::Integer(LABEL_VERSION_V1 as i64));
        map.insert("src".to_owned(), DrislValue::String(self.src.as_str().to_owned()));
        map.insert("uri".to_owned(), DrislValue::String(self.uri.clone()));
        map.insert("val".to_owned(), DrislValue::String(self.val.clone()));
        map.insert("cts".to_owned(), DrislValue::String(self.cts.as_str().to_owned()));
        if let Some(cid) = self.cid {
            map.insert("cid".to_owned(), DrislValue::String(cid.to_string()));
        }
        if self.neg {
            map.insert("neg".to_owned(), DrislValue::Bool(true));
        }
        if let Some(exp) = &self.exp {
            map.insert("exp".to_owned(), DrislValue::String(exp.as_str().to_owned()));
        }
        Ok(map)
    }

    /// Encodes the canonical unsigned label preimage into DRISL-CBOR bytes.
    pub fn unsigned_cbor_bytes(&self) -> Result<Vec<u8>> {
        let map = self.to_canonical_drisl_map()?;
        to_drisl_cbor(&DrislValue::Map(map))
    }

    /// Signs the canonical DRISL-CBOR preimage with low-S compact 64-byte ECDSA.
    pub fn sign(&self, key: &SigningKey) -> Result<SignedLabel> {
        let preimage = self.unsigned_cbor_bytes()?;
        let sig = key.sign(&preimage).to_vec();
        Ok(SignedLabel {
            label: self.clone(),
            sig,
        })
    }
}

/// Cryptographically signed ATProto label (`com.atproto.label.defs#label`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedLabel {
    pub label: UnsignedLabel,
    /// Compact 64-byte low-S ECDSA signature over `SHA-256(unsigned_cbor_bytes)`.
    pub sig: Vec<u8>,
}

impl SignedLabel {
    /// Strictly verifies this label's low-S ECDSA signature against `key`.
    pub fn verify(&self, key: &VerifyingKey) -> Result<()> {
        self.label.validate()?;
        if self.sig.len() != 64 {
            return Err(AtprotoError::InvalidSignature);
        }
        let preimage = self.label.unsigned_cbor_bytes()?;
        key.verify(&preimage, &self.sig)
    }

    /// Verifies this signed label against `did_doc` using ONLY `#atproto_label`.
    ///
    /// **CRITICAL**: Per ATProto Label spec, NEVER falls back to `#atproto`!
    pub fn verify_with_did_doc(&self, did_doc: &DidDocument) -> Result<()> {
        if did_doc.id != self.label.src {
            return Err(AtprotoError::Label(format!(
                "DID document id '{}' does not match label src '{}'",
                did_doc.id, self.label.src
            )));
        }
        let vm = did_doc
            .atproto_label_key()
            .ok_or(AtprotoError::MissingLabelSigningKey)?;
        let vk = VerifyingKey::from_verification_method(vm)?;
        self.verify(&vk)
    }

    /// Converts this signed label into its canonical `DrislValue::Map` (without `$type`).
    pub fn to_drisl_value(&self) -> Result<DrislValue> {
        let mut map = self.label.to_canonical_drisl_map()?;
        if self.sig.len() != 64 {
            return Err(AtprotoError::Label(format!(
                "signed label 'sig' must be 64 bytes, got {}",
                self.sig.len()
            )));
        }
        map.insert("sig".to_owned(), DrislValue::Bytes(self.sig.clone()));
        Ok(DrislValue::Map(map))
    }

    /// Encodes this signed label as canonical DRISL-CBOR bytes.
    pub fn to_cbor(&self) -> Result<Vec<u8>> {
        let val = self.to_drisl_value()?;
        to_drisl_cbor(&val)
    }

    /// Decodes a signed label from canonical DRISL-CBOR bytes (stripping `$type`, omitting `neg: false`).
    pub fn from_cbor(bytes: &[u8]) -> Result<Self> {
        let val = from_drisl_cbor(bytes)?;
        Self::from_drisl_value(&val)
    }

    /// Encodes this signed label as ATProto JSON (`sig` encoded as `{"$bytes": "..."}`).
    pub fn to_json(&self) -> Result<JsonValue> {
        let val = self.to_drisl_value()?;
        Ok(to_atproto_json(&val))
    }

    /// Decodes a signed label from ATProto JSON (stripping `$type`, handling `{"$bytes": ...}`).
    pub fn from_json(json: &JsonValue) -> Result<Self> {
        let val = from_atproto_json(json)?;
        Self::from_drisl_value(&val)
    }

    /// Parses a `SignedLabel` from a `DrislValue::Map` while stripping `$type` and normalizing empty optional fields.
    pub fn from_drisl_value(val: &DrislValue) -> Result<Self> {
        let DrislValue::Map(map) = val else {
            return Err(AtprotoError::Label("label must be a map".to_owned()));
        };

        let ver = match map.get("ver") {
            Some(DrislValue::Integer(v)) if *v >= 0 => *v as u64,
            _ => {
                return Err(AtprotoError::Label(
                    "label missing required integer 'ver'".to_owned(),
                ));
            }
        };

        let Some(DrislValue::String(src_str)) = map.get("src") else {
            return Err(AtprotoError::Label("label missing string 'src'".to_owned()));
        };
        let src = Did::parse(src_str)?;

        let Some(DrislValue::String(uri)) = map.get("uri") else {
            return Err(AtprotoError::Label("label missing string 'uri'".to_owned()));
        };

        let Some(DrislValue::String(val_str)) = map.get("val") else {
            return Err(AtprotoError::Label("label missing string 'val'".to_owned()));
        };

        let Some(DrislValue::String(cts_str)) = map.get("cts") else {
            return Err(AtprotoError::Label("label missing string 'cts'".to_owned()));
        };
        let cts = Datetime::parse(cts_str)?;

        let cid = match map.get("cid") {
            None | Some(DrislValue::Null) => None,
            Some(DrislValue::String(s)) if s.is_empty() => None,
            Some(DrislValue::String(s)) => Some(CidV1::from_str(s)?),
            _ => {
                return Err(AtprotoError::Label(
                    "label 'cid' must be a base32 CIDv1 string".to_owned(),
                ));
            }
        };

        let neg = match map.get("neg") {
            None | Some(DrislValue::Null) => false,
            Some(DrislValue::Bool(b)) => *b,
            _ => {
                return Err(AtprotoError::Label(
                    "label 'neg' must be a boolean".to_owned(),
                ));
            }
        };

        let exp = match map.get("exp") {
            None | Some(DrislValue::Null) => None,
            Some(DrislValue::String(s)) if s.is_empty() => None,
            Some(DrislValue::String(s)) => Some(Datetime::parse(s)?),
            _ => {
                return Err(AtprotoError::Label(
                    "label 'exp' must be a datetime string".to_owned(),
                ));
            }
        };

        let Some(DrislValue::Bytes(sig)) = map.get("sig") else {
            return Err(AtprotoError::Label(
                "signed label missing byte-string 'sig'".to_owned(),
            ));
        };

        // Ensure no unknown fields beyond allowed label keys + optional "$type".
        for key in map.keys() {
            let allowed = matches!(
                key.as_str(),
                "$type" | "ver" | "src" | "uri" | "cid" | "val" | "neg" | "cts" | "exp" | "sig"
            );
            if !allowed {
                return Err(AtprotoError::Label(format!(
                    "unexpected field '{key}' in label"
                )));
            }
        }

        let label = UnsignedLabel {
            ver,
            src,
            uri: uri.clone(),
            cid,
            val: val_str.clone(),
            neg,
            cts,
            exp,
        };
        label.validate()?;
        Ok(Self {
            label,
            sig: sig.clone(),
        })
    }
}
