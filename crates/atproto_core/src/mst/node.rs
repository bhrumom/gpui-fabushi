//! Prefix-compressed MST Node DRISL-CBOR wire format (`{l, e: [{p, k, v, t}]}`).

use std::collections::BTreeMap;

use crate::cbor::{DrislValue, from_drisl_cbor, to_drisl_cbor};
use crate::cid::{CidCodec, CidV1};
use crate::error::{AtprotoError, Result};
use crate::mst::key::MAX_MST_KEY_LEN;

/// Maximum permitted entry count in a single MST node (matches `indigo` `cbor_gen.go`).
pub const MAX_MST_NODE_ENTRIES: usize = 8192;

/// Canonical CIDv1 of the empty MST root `{e: [], l: null}`.
pub const EMPTY_MST_ROOT_CID_STR: &str =
    "bafyreie5737gdxlw5i64vzichcalba3z2v5n6icifvx5xytvske7mr3hpm";

/// Prefix-compressed entry inside a serialized MST node (`{k, p, t, v}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MstEntryData {
    /// Count of bytes shared with the previous key in this node (`e[0].p == 0`).
    pub p: u64,
    /// Key suffix bytes (encoded as CBOR byte string, NOT text string).
    pub k: Vec<u8>,
    /// Record value CID (`dag-cbor` CIDv1).
    pub v: CidV1,
    /// Optional right-hand subtree CID (`dag-cbor` CIDv1, serialized as `null` when `None`).
    pub t: Option<CidV1>,
}

/// Wire representation of a single MST node (`{e, l}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MstNodeData {
    /// Optional left-most subtree CID (ALWAYS serialized in CBOR, as `null` when `None`).
    pub l: Option<CidV1>,
    /// Ordered prefix-compressed key entries.
    pub e: Vec<MstEntryData>,
}

impl MstNodeData {
    /// Encodes this MST node into canonical DRISL-CBOR bytes.
    pub fn to_cbor(&self) -> Result<Vec<u8>> {
        if self.e.len() > MAX_MST_NODE_ENTRIES {
            return Err(AtprotoError::InvalidMstStructure(format!(
                "MST node entry count {} exceeds limit {MAX_MST_NODE_ENTRIES}",
                self.e.len()
            )));
        }
        let mut entries_val = Vec::with_capacity(self.e.len());
        for entry in &self.e {
            let mut emap = BTreeMap::new();
            emap.insert("k".to_owned(), DrislValue::Bytes(entry.k.clone()));
            emap.insert("p".to_owned(), DrislValue::Integer(entry.p as i64));
            emap.insert(
                "t".to_owned(),
                entry.t.map_or(DrislValue::Null, DrislValue::Link),
            );
            emap.insert("v".to_owned(), DrislValue::Link(entry.v));
            entries_val.push(DrislValue::Map(emap));
        }

        let mut root_map = BTreeMap::new();
        root_map.insert("e".to_owned(), DrislValue::Array(entries_val));
        root_map.insert(
            "l".to_owned(),
            self.l.map_or(DrislValue::Null, DrislValue::Link),
        );

        to_drisl_cbor(&DrislValue::Map(root_map))
    }

    /// Decodes a canonical DRISL-CBOR MST node strictly validating wire shape and field types.
    pub fn from_cbor(bytes: &[u8]) -> Result<Self> {
        let DrislValue::Map(mut root_map) = from_drisl_cbor(bytes)? else {
            return Err(AtprotoError::InvalidMstStructure(
                "MST node CBOR must be a map".to_owned(),
            ));
        };
        if root_map.len() != 2 {
            return Err(AtprotoError::InvalidMstStructure(
                "MST node map must contain exact keys 'e' and 'l'".to_owned(),
            ));
        }

        let l = match root_map.remove("l") {
            Some(DrislValue::Null) => None,
            Some(DrislValue::Link(cid)) => {
                require_dag_cbor_cid(cid, "MST node 'l'")?;
                Some(cid)
            }
            _ => {
                return Err(AtprotoError::InvalidMstStructure(
                    "MST node 'l' must be a Tag-42 CID link or null".to_owned(),
                ));
            }
        };

        let Some(DrislValue::Array(raw_entries)) = root_map.remove("e") else {
            return Err(AtprotoError::InvalidMstStructure(
                "MST node 'e' must be an array".to_owned(),
            ));
        };
        if raw_entries.len() > MAX_MST_NODE_ENTRIES {
            return Err(AtprotoError::InvalidMstStructure(format!(
                "MST node entry count {} exceeds maximum {MAX_MST_NODE_ENTRIES}",
                raw_entries.len()
            )));
        }

        let mut e = Vec::with_capacity(raw_entries.len());
        for raw_entry in raw_entries {
            let DrislValue::Map(mut emap) = raw_entry else {
                return Err(AtprotoError::InvalidMstStructure(
                    "MST entry must be a map".to_owned(),
                ));
            };
            if emap.len() != 4 {
                return Err(AtprotoError::InvalidMstStructure(
                    "MST entry map must contain exact keys 'k', 'p', 't', 'v'".to_owned(),
                ));
            }

            let Some(DrislValue::Bytes(k)) = emap.remove("k") else {
                return Err(AtprotoError::InvalidMstStructure(
                    "MST entry 'k' must be a CBOR byte string".to_owned(),
                ));
            };
            let p = match emap.remove("p") {
                Some(DrislValue::Integer(n)) if n >= 0 && (n as usize) <= MAX_MST_KEY_LEN => {
                    n as u64
                }
                _ => {
                    return Err(AtprotoError::InvalidMstStructure(
                        "MST entry 'p' must be an integer in 0..=1024".to_owned(),
                    ));
                }
            };
            let t = match emap.remove("t") {
                Some(DrislValue::Null) => None,
                Some(DrislValue::Link(cid)) => {
                    require_dag_cbor_cid(cid, "MST entry 't'")?;
                    Some(cid)
                }
                _ => {
                    return Err(AtprotoError::InvalidMstStructure(
                        "MST entry 't' must be a Tag-42 CID link or null".to_owned(),
                    ));
                }
            };
            let v = match emap.remove("v") {
                Some(DrislValue::Link(cid)) => {
                    require_dag_cbor_cid(cid, "MST entry 'v'")?;
                    cid
                }
                _ => {
                    return Err(AtprotoError::InvalidMstStructure(
                        "MST entry 'v' must be a Tag-42 CID link".to_owned(),
                    ));
                }
            };

            e.push(MstEntryData { p, k, v, t });
        }

        Ok(Self { l, e })
    }
}

pub(crate) fn require_dag_cbor_cid(cid: CidV1, context: &str) -> Result<()> {
    if cid.codec() != CidCodec::DagCbor {
        return Err(AtprotoError::InvalidMstStructure(format!(
            "{context} CID must use dag-cbor codec (0x71)"
        )));
    }
    Ok(())
}
