//! ATProto Repository Commit v3 (`CommitV3`) DRISL-CBOR serialization & ECDSA signing.

use std::collections::BTreeMap;

use crate::cbor::{DrislValue, from_drisl_cbor, to_drisl_cbor};
use crate::cid::{CidCodec, CidV1};
use crate::crypto::{SigningKey, VerifyingKey};
use crate::error::{AtprotoError, Result};
use crate::syntax::{Did, Tid};

/// Required repository commit format version (`3`).
pub const COMMIT_VERSION_V3: u64 = 3;

/// ATProto Repository Commit v3.
///
/// **CRITICAL wire invariant**: the `"prev"` field is ALWAYS serialized in DRISL-CBOR
/// (as CBOR `null` when `None`), and decoding rejects commits omitting the `"prev"` key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitV3 {
    pub did: Did,
    pub version: u64,
    pub data: CidV1,
    pub rev: Tid,
    pub prev: Option<CidV1>,
    pub sig: Option<Vec<u8>>,
}

impl CommitV3 {
    /// Creates an unsigned Commit v3 ready to be signed via [`CommitV3::sign`].
    pub fn new_unsigned(did: Did, data: CidV1, rev: Tid, prev: Option<CidV1>) -> Self {
        Self {
            did,
            version: COMMIT_VERSION_V3,
            data,
            rev,
            prev,
            sig: None,
        }
    }

    /// Validates all structural invariants of a signed Commit v3.
    pub fn verify_structure(&self) -> Result<()> {
        if self.version != COMMIT_VERSION_V3 {
            return Err(AtprotoError::Commit(format!(
                "unsupported commit version {} (expected {COMMIT_VERSION_V3})",
                self.version
            )));
        }
        if self.data.codec() != CidCodec::DagCbor {
            return Err(AtprotoError::Commit(
                "commit 'data' CID must use dag-cbor codec (0x71)".to_owned(),
            ));
        }
        if let Some(prev) = self.prev
            && prev.codec() != CidCodec::DagCbor
        {
            return Err(AtprotoError::Commit(
                "commit 'prev' CID must use dag-cbor codec (0x71)".to_owned(),
            ));
        }
        match &self.sig {
            Some(s) if s.len() == 64 => Ok(()),
            Some(s) => Err(AtprotoError::Commit(format!(
                "commit signature must be 64 bytes, got {}",
                s.len()
            ))),
            None => Err(AtprotoError::Commit(
                "commit is missing required 'sig' field".to_owned(),
            )),
        }
    }

    /// Encodes the 5-key unsigned Commit v3 preimage to canonical DRISL-CBOR bytes
    /// (`did`, `rev`, `data`, `prev` [ALWAYS present!], `version` — NO `sig`).
    pub fn unsigned_bytes(&self) -> Result<Vec<u8>> {
        if self.version != COMMIT_VERSION_V3 {
            return Err(AtprotoError::Commit(format!(
                "unsupported commit version {} (expected {COMMIT_VERSION_V3})",
                self.version
            )));
        }
        if self.data.codec() != CidCodec::DagCbor {
            return Err(AtprotoError::Commit(
                "commit 'data' CID must use dag-cbor codec (0x71)".to_owned(),
            ));
        }
        if let Some(prev) = self.prev
            && prev.codec() != CidCodec::DagCbor
        {
            return Err(AtprotoError::Commit(
                "commit 'prev' CID must use dag-cbor codec (0x71)".to_owned(),
            ));
        }
        to_drisl_cbor(&DrislValue::Map(self.unsigned_map()))
    }

    /// Signs this commit using `key` (compact 64-byte low-S ECDSA over SHA-256(unsigned_bytes)).
    pub fn sign(&mut self, key: &SigningKey) -> Result<()> {
        let preimage = self.unsigned_bytes()?;
        let sig = key.sign(&preimage);
        self.sig = Some(sig.to_vec());
        Ok(())
    }

    /// Strictly verifies this commit's low-S ECDSA signature against `key`.
    pub fn verify(&self, key: &VerifyingKey) -> Result<()> {
        self.verify_structure()?;
        let preimage = self.unsigned_bytes()?;
        let sig = self
            .sig
            .as_deref()
            .ok_or_else(|| AtprotoError::Commit("commit missing signature bytes".to_owned()))?;
        key.verify(&preimage, sig)
    }

    /// Encodes the 6-key signed Commit v3 to canonical DRISL-CBOR bytes.
    pub fn to_cbor(&self) -> Result<Vec<u8>> {
        self.verify_structure()?;
        let mut map = self.unsigned_map();
        let sig = self
            .sig
            .clone()
            .ok_or_else(|| AtprotoError::Commit("commit missing signature bytes".to_owned()))?;
        map.insert("sig".to_owned(), DrislValue::Bytes(sig));
        to_drisl_cbor(&DrislValue::Map(map))
    }

    /// Decodes a signed Commit v3 from strict DRISL-CBOR bytes, rejecting commits missing `"prev"`.
    pub fn from_cbor(bytes: &[u8]) -> Result<Self> {
        let DrislValue::Map(mut map) = from_drisl_cbor(bytes)? else {
            return Err(AtprotoError::Commit("commit CBOR must be a map".to_owned()));
        };
        if map.len() != 6 {
            return Err(AtprotoError::Commit(format!(
                "signed Commit v3 must contain exact 6 keys (did, rev, sig, data, prev, version), got {}",
                map.len()
            )));
        }

        let Some(DrislValue::String(did_str)) = map.remove("did") else {
            return Err(AtprotoError::Commit("commit missing string 'did'".to_owned()));
        };
        let did = Did::parse(&did_str)?;

        let Some(DrislValue::Integer(ver)) = map.remove("version") else {
            return Err(AtprotoError::Commit(
                "commit missing integer 'version'".to_owned(),
            ));
        };
        if ver != COMMIT_VERSION_V3 as i64 {
            return Err(AtprotoError::Commit(format!(
                "unsupported commit version {ver} (expected {COMMIT_VERSION_V3})"
            )));
        }

        let Some(DrislValue::Link(data)) = map.remove("data") else {
            return Err(AtprotoError::Commit(
                "commit missing Tag-42 CID 'data'".to_owned(),
            ));
        };

        let Some(DrislValue::String(rev_str)) = map.remove("rev") else {
            return Err(AtprotoError::Commit("commit missing string 'rev'".to_owned()));
        };
        let rev = Tid::parse(&rev_str)?;

        // Mandatory key presence check for "prev" (even when null)!
        let prev = match map.remove("prev") {
            Some(DrislValue::Null) => None,
            Some(DrislValue::Link(cid)) => Some(cid),
            Some(_) => {
                return Err(AtprotoError::Commit(
                    "commit 'prev' must be a Tag-42 CID or null".to_owned(),
                ));
            }
            None => {
                return Err(AtprotoError::Commit(
                    "commit missing required 'prev' key (must be present even as null)".to_owned(),
                ));
            }
        };

        let Some(DrislValue::Bytes(sig)) = map.remove("sig") else {
            return Err(AtprotoError::Commit(
                "commit missing byte-string 'sig'".to_owned(),
            ));
        };

        let commit = Self {
            did,
            version: COMMIT_VERSION_V3,
            data,
            rev,
            prev,
            sig: Some(sig),
        };
        commit.verify_structure()?;
        Ok(commit)
    }

    /// Computes the blessed `dag-cbor` CIDv1 of the signed commit block.
    pub fn cid(&self) -> Result<CidV1> {
        let bytes = self.to_cbor()?;
        Ok(CidV1::cid_for_dag_cbor(&bytes))
    }

    fn unsigned_map(&self) -> BTreeMap<String, DrislValue> {
        let mut map = BTreeMap::new();
        map.insert("did".to_owned(), DrislValue::String(self.did.as_str().to_owned()));
        map.insert("rev".to_owned(), DrislValue::String(self.rev.as_str().to_owned()));
        map.insert("data".to_owned(), DrislValue::Link(self.data));
        // Always include "prev" key, using CBOR null when None.
        map.insert(
            "prev".to_owned(),
            self.prev.map_or(DrislValue::Null, DrislValue::Link),
        );
        map.insert("version".to_owned(), DrislValue::Integer(self.version as i64));
        map
    }
}
