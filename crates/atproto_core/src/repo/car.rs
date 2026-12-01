//! Strict CARv1 (Content Addressable aRchive v1) reader & writer with canonical LEB128 varints
//! and mandatory SHA-256 block CID verification.

use std::collections::BTreeMap;

use crate::cbor::{DrislValue, from_drisl_cbor, to_drisl_cbor};
use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};

/// Default maximum permitted byte size of a single CARv1 header or block section (32 MiB).
pub const DEFAULT_MAX_CAR_SECTION_SIZE: usize = 32 * 1024 * 1024;

/// CARv1 header (`{roots: [CidV1...], version: 1}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CarV1Header {
    pub version: u64,
    pub roots: Vec<CidV1>,
}

impl CarV1Header {
    /// Creates a valid CARv1 header with `version = 1`.
    pub fn new(roots: Vec<CidV1>) -> Self {
        Self { version: 1, roots }
    }

    /// Encodes the CARv1 header as canonical DRISL-CBOR (`{"roots": [...], "version": 1}`).
    pub fn to_cbor(&self) -> Result<Vec<u8>> {
        if self.version != 1 {
            return Err(AtprotoError::Car(format!(
                "unsupported CAR version {} (expected 1)",
                self.version
            )));
        }
        let mut map = BTreeMap::new();
        let roots_val: Vec<DrislValue> = self.roots.iter().copied().map(DrislValue::Link).collect();
        map.insert("roots".to_owned(), DrislValue::Array(roots_val));
        map.insert("version".to_owned(), DrislValue::Integer(1));
        to_drisl_cbor(&DrislValue::Map(map))
    }

    /// Decodes a CARv1 header from strict DRISL-CBOR bytes.
    pub fn from_cbor(bytes: &[u8]) -> Result<Self> {
        let DrislValue::Map(mut map) = from_drisl_cbor(bytes)? else {
            return Err(AtprotoError::Car("CARv1 header must be a CBOR map".to_owned()));
        };
        if map.len() != 2 {
            return Err(AtprotoError::Car(
                "CARv1 header must contain exact keys 'roots' and 'version'".to_owned(),
            ));
        }
        match map.remove("version") {
            Some(DrislValue::Integer(1)) => {}
            Some(DrislValue::Integer(other)) => {
                return Err(AtprotoError::Car(format!(
                    "unsupported CAR version {other} (expected 1)"
                )));
            }
            _ => {
                return Err(AtprotoError::Car(
                    "CARv1 header missing integer 'version'".to_owned(),
                ));
            }
        }
        let Some(DrislValue::Array(raw_roots)) = map.remove("roots") else {
            return Err(AtprotoError::Car(
                "CARv1 header 'roots' must be an array of CIDs".to_owned(),
            ));
        };
        let mut roots = Vec::with_capacity(raw_roots.len());
        for item in raw_roots {
            match item {
                DrislValue::Link(cid) => roots.push(cid),
                _ => {
                    return Err(AtprotoError::Car(
                        "CARv1 header 'roots' entry must be a Tag-42 CIDv1".to_owned(),
                    ));
                }
            }
        }
        Ok(Self { version: 1, roots })
    }
}

/// Encodes an unsigned 64-bit integer in canonical LEB128 varint format.
pub fn encode_uvarint(mut n: u64, out: &mut Vec<u8>) {
    while n >= 0x80 {
        out.push(((n as u8) & 0x7F) | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// Decodes a canonical unsigned LEB128 varint from `input`.
///
/// Returns `Ok(None)` ONLY when `input` is cleanly empty (EOF before a section).
/// Rejects truncated varints, >64-bit overflows, and non-canonical overlong varints (`0x80 0x00`).
pub fn decode_uvarint(input: &[u8]) -> Result<Option<(u64, usize)>> {
    if input.is_empty() {
        return Ok(None);
    }
    let mut acc = 0u64;
    let mut shift = 0u32;
    for (idx, &byte) in input.iter().enumerate() {
        if idx == 9 && byte > 1 {
            return Err(AtprotoError::Car("uvarint overflows 64 bits".to_owned()));
        }
        if byte == 0 && idx > 0 {
            return Err(AtprotoError::Car(
                "non-canonical overlong uvarint encoding".to_owned(),
            ));
        }
        acc |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Ok(Some((acc, idx + 1)));
        }
        shift += 7;
        if shift >= 64 {
            return Err(AtprotoError::Car("uvarint exceeds 10 bytes".to_owned()));
        }
    }
    Err(AtprotoError::Car("truncated uvarint at EOF".to_owned()))
}

/// Builder writing a CARv1 archive in deterministic block insertion order.
#[derive(Clone, Debug)]
pub struct CarV1Writer {
    header: CarV1Header,
    blocks: Vec<(CidV1, Vec<u8>)>,
}

impl CarV1Writer {
    /// Creates a new CARv1 writer for `roots`.
    pub fn new(roots: Vec<CidV1>) -> Self {
        Self {
            header: CarV1Header::new(roots),
            blocks: Vec::new(),
        }
    }

    /// Appends a `(cid, data)` block to the CARv1 archive.
    pub fn add_block(&mut self, cid: CidV1, data: Vec<u8>) {
        self.blocks.push((cid, data));
    }

    /// Serializes the CARv1 header and all blocks to raw bytes.
    pub fn finish(&self) -> Result<Vec<u8>> {
        let header_cbor = self.header.to_cbor()?;
        let mut out = Vec::with_capacity(header_cbor.len() + 64);
        encode_uvarint(header_cbor.len() as u64, &mut out);
        out.extend_from_slice(&header_cbor);

        for (cid, data) in &self.blocks {
            let cid_bytes = cid.to_bytes();
            let section_len = (cid_bytes.len() + data.len()) as u64;
            encode_uvarint(section_len, &mut out);
            out.extend_from_slice(&cid_bytes);
            out.extend_from_slice(data);
        }
        Ok(out)
    }
}

/// Parsed CARv1 archive containing header and ordered blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CarV1Reader {
    header: CarV1Header,
    blocks: Vec<(CidV1, Vec<u8>)>,
}

impl CarV1Reader {
    /// Reads and verifies a CARv1 archive with mandatory SHA-256 CID verification for every block.
    pub fn read(bytes: &[u8]) -> Result<Self> {
        Self::read_with_options(bytes, true, DEFAULT_MAX_CAR_SECTION_SIZE)
    }

    /// Reads a CARv1 archive without verifying block SHA-256 digests (forensic/diagnostic use only).
    pub fn read_unchecked(bytes: &[u8]) -> Result<Self> {
        Self::read_with_options(bytes, false, DEFAULT_MAX_CAR_SECTION_SIZE)
    }

    /// Reads a CARv1 archive with configurable CID verification and maximum section size bound.
    pub fn read_with_options(
        bytes: &[u8],
        verify_cids: bool,
        max_section_size: usize,
    ) -> Result<Self> {
        let Some((hdr_len_u64, consumed)) = decode_uvarint(bytes)? else {
            return Err(AtprotoError::Car("empty CARv1 input".to_owned()));
        };
        let hdr_len = check_section_len(hdr_len_u64, bytes.len() - consumed, max_section_size)?;
        let hdr_end = consumed + hdr_len;
        let header = CarV1Header::from_cbor(&bytes[consumed..hdr_end])?;

        let mut pos = hdr_end;
        let mut blocks = Vec::new();
        while let Some((sec_len_u64, varint_len)) = decode_uvarint(&bytes[pos..])? {
            pos += varint_len;
            let sec_len = check_section_len(sec_len_u64, bytes.len() - pos, max_section_size)?;
            let section = &bytes[pos..pos + sec_len];
            pos += sec_len;

            let (cid, cid_len) = CidV1::from_bytes_prefix(section)?;
            let block_data = &section[cid_len..];
            if verify_cids && !cid.verify_bytes(block_data) {
                let actual = match cid.codec() {
                    crate::cid::CidCodec::DagCbor => CidV1::cid_for_dag_cbor(block_data),
                    crate::cid::CidCodec::Raw => CidV1::cid_for_raw(block_data),
                };
                return Err(AtprotoError::CarHashMismatch {
                    expected: cid.to_string(),
                    actual: actual.to_string(),
                });
            }
            blocks.push((cid, block_data.to_vec()));
        }

        Ok(Self { header, blocks })
    }

    /// Reads a verified CARv1 archive requiring exactly one root CID, returning `(root_cid, block_map)`.
    pub fn read_with_single_root(bytes: &[u8]) -> Result<(CidV1, BTreeMap<CidV1, Vec<u8>>)> {
        let parsed = Self::read(bytes)?;
        if parsed.header.roots.len() != 1 {
            return Err(AtprotoError::Car(format!(
                "expected exactly 1 CARv1 root, got {}",
                parsed.header.roots.len()
            )));
        }
        let root = parsed.header.roots[0];
        let map = parsed.blocks.into_iter().collect();
        Ok((root, map))
    }

    /// Returns the parsed CARv1 header.
    pub fn header(&self) -> &CarV1Header {
        &self.header
    }

    /// Returns the ordered list of `(CidV1, block_bytes)` entries.
    pub fn blocks(&self) -> &[(CidV1, Vec<u8>)] {
        &self.blocks
    }

    /// Consumes the reader and collects all blocks into a `BTreeMap<CidV1, Vec<u8>>`.
    pub fn into_block_map(self) -> BTreeMap<CidV1, Vec<u8>> {
        self.blocks.into_iter().collect()
    }
}

fn check_section_len(len_u64: u64, remaining: usize, max_section_size: usize) -> Result<usize> {
    if len_u64 == 0 {
        return Err(AtprotoError::Car(
            "CARv1 section length must be greater than zero".to_owned(),
        ));
    }
    let len = usize::try_from(len_u64)
        .map_err(|_| AtprotoError::Car("CARv1 section length overflows usize".to_owned()))?;
    if len > max_section_size {
        return Err(AtprotoError::Car(format!(
            "CARv1 section length {len} exceeds maximum {max_section_size}"
        )));
    }
    if len > remaining {
        return Err(AtprotoError::Car(format!(
            "truncated CARv1 section: need {len} bytes, only {remaining} remaining"
        )));
    }
    Ok(len)
}
