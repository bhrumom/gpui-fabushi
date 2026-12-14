//! `.fbworld` v1 zero-copy 64-byte cache-line aligned binary scene format.
//!
//! Layout:
//! - Bytes `0..64`: fixed preamble (`FBWLD001`, version, feature flags, total length,
//!   SHA-256 content digest covering bytes `64..total_bytes`, section count).
//! - Bytes `64..192`: section directory (6 descriptors x 16 bytes + 32 bytes reserved).
//! - Bytes `192..`: 64-byte aligned sections for [`WorldHeader`], [`MeshletChunk`],
//!   [`GaussianSplatChunk`], [`RadianceCell`], [`ShaderArchiveSection`], and [`SceneSnapshotMeta`].

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use super::format_codec::{
    GAUSSIAN_SPLAT_BYTES, GaussianSplatChunk, MESHLET_CHUNK_BYTES, MeshletChunk,
    RADIANCE_CELL_BYTES, RadianceCell, f16_to_f32, f32_to_f16, hash_voxel_coord,
    pack_quat_smallest3, unpack_quat_smallest3,
};
use super::format_codec::{read_u32_le, read_u64_le};

/// Canonical 8-byte `.fbworld` v1 file magic.
pub const FBWORLD_MAGIC: [u8; 8] = *b"FBWLD001";
/// Current `.fbworld` binary schema version.
pub const FBWORLD_VERSION: u32 = 1;
/// Cache-line byte alignment enforced for all section starts and memory buffers.
pub const FBWORLD_ALIGNMENT: usize = 64;
/// Fixed preamble size in bytes.
pub const FBWORLD_PREAMBLE_BYTES: usize = 64;
/// Fixed section directory size in bytes (2 cache lines).
pub const FBWORLD_DIRECTORY_BYTES: usize = 128;
/// Total fixed header overhead before first section payload.
pub const FBWORLD_MIN_BYTES: usize = FBWORLD_PREAMBLE_BYTES + FBWORLD_DIRECTORY_BYTES;
/// Number of fixed sections in `.fbworld` v1.
pub const FBWORLD_SECTION_COUNT: usize = 6;

/// Feature flag bitmask values stored in [`WorldHeader::feature_flags`] and file preamble.
pub const FEATURE_MESHLETS: u32 = 1 << 0;
pub const FEATURE_GAUSSIAN_SPLATS: u32 = 1 << 1;
pub const FEATURE_RADIANCE_GRID: u32 = 1 << 2;
pub const FEATURE_SHADER_ARCHIVE: u32 = 1 << 3;
pub const FEATURE_SPACEWARP_READY: u32 = 1 << 4;
pub const FEATURE_SNAPSHOT_COW: u32 = 1 << 5;

const SECTION_HEADER: usize = 0;
const SECTION_MESHLETS: usize = 1;
const SECTION_SPLATS: usize = 2;
const SECTION_RADIANCE: usize = 3;
const SECTION_SHADER_ARCHIVE: usize = 4;
const SECTION_SNAPSHOT_META: usize = 5;

const SECTION_NAMES: [&str; FBWORLD_SECTION_COUNT] = [
    "header",
    "meshlets",
    "gaussian_splats",
    "radiance_cells",
    "shader_archive",
    "snapshot_meta",
];

/// Errors produced when building, validating, or reading a `.fbworld` archive.
#[derive(Debug, Error)]
pub enum WorldFormatError {
    #[error("fbworld payload too short: expected at least {expected} bytes, got {actual}")]
    TooShort { expected: usize, actual: usize },
    #[error("invalid fbworld magic: expected FBWLD001, got {0:?}")]
    InvalidMagic([u8; 8]),
    #[error("unsupported fbworld version: {0}")]
    UnsupportedVersion(u32),
    #[error("invalid fbworld section count: {0}")]
    InvalidSectionCount(u32),
    #[error("fbworld declared total length {declared} does not match actual {actual}")]
    LengthMismatch { declared: usize, actual: usize },
    #[error("fbworld SHA-256 digest mismatch: expected {expected}, actual {actual}")]
    DigestMismatch { expected: String, actual: String },
    #[error("fbworld section `{section}` offset {offset} is not 64-byte aligned")]
    MisalignedSection { section: &'static str, offset: usize },
    #[error("fbworld section `{section}` range {offset}..+{len} exceeds archive length {total}")]
    OutOfBounds {
        section: &'static str,
        offset: usize,
        len: usize,
        total: usize,
    },
    #[error("fbworld section `{section}` length {len} is not a multiple of stride {stride}")]
    InvalidStride {
        section: &'static str,
        len: usize,
        stride: usize,
    },
    #[error("invalid fbworld metadata JSON: {0}")]
    InvalidMetadata(String),
    #[error("fbworld size overflow while laying out `{0}`")]
    SizeOverflow(&'static str),
}

/// Safe, immutable, 64-byte cache-line aligned byte buffer for zero-copy section slicing.
#[derive(Clone, Debug)]
pub struct AlignedWorldBytes {
    backing: Arc<[u8]>,
    start: usize,
    len: usize,
}

impl AlignedWorldBytes {
    /// Copies `src` into a single 64-byte aligned reference-counted backing allocation.
    pub fn from_bytes(src: &[u8]) -> Result<Self, WorldFormatError> {
        let alloc_len = src
            .len()
            .checked_add(FBWORLD_ALIGNMENT)
            .ok_or(WorldFormatError::SizeOverflow("aligned_bytes"))?;
        let mut backing: Arc<[u8]> = vec![0u8; alloc_len].into();
        let start = {
            let slice = Arc::get_mut(&mut backing)
                .ok_or(WorldFormatError::SizeOverflow("unique_arc"))?;
            let addr = slice.as_ptr() as usize;
            let pad = (FBWORLD_ALIGNMENT - (addr % FBWORLD_ALIGNMENT)) % FBWORLD_ALIGNMENT;
            slice[pad..pad + src.len()].copy_from_slice(src);
            pad
        };
        Ok(Self {
            backing,
            start,
            len: src.len(),
        })
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.backing[self.start..self.start + self.len]
    }

    #[inline]
    pub fn is_cache_line_aligned(&self) -> bool {
        (self.as_slice().as_ptr() as usize) % FBWORLD_ALIGNMENT == 0
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Keyframe on a world's deterministic camera tour spline.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraKeyframe {
    pub time_secs: f32,
    pub position: [f32; 3],
    pub target: [f32; 3],
    pub up: [f32; 3],
    pub fov_deg: f32,
}

/// High-level scene metadata stored in `.fbworld` section 0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldHeader {
    pub world_id: String,
    pub title: String,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    pub camera_tour: Vec<CameraKeyframe>,
    pub vertex_count: u32,
    pub meshlet_count: u32,
    pub splat_count: u32,
    pub radiance_cell_count: u32,
    pub target_fps: u16,
    pub feature_flags: u32,
    pub background_rgba: [u8; 4],
    pub ambient_rgb: [f32; 3],
    pub sun_direction: [f32; 3],
    pub sun_color: [f32; 3],
    pub source_fapp_sha256: String,
}

/// Persistent GPU pipeline binary cache payload (`MTLBinaryArchive` / `VkPipelineCache`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShaderArchiveSection {
    pub backend: String,
    pub target_arch: String,
    pub source_sha256: String,
    pub pipeline_binary: Vec<u8>,
}

/// Deterministic scene state snapshot metadata enabling `<2ms` copy-on-write resume.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneSnapshotMeta {
    pub snapshot_id: String,
    pub created_at_ms: u64,
    pub camera_position: [f32; 3],
    pub camera_target: [f32; 3],
    pub camera_fov_deg: f32,
    pub tour_time_secs: f32,
    pub state_digest_sha256: String,
    pub cow_parent_digest: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SectionRange {
    offset: usize,
    len: usize,
}

/// Validated zero-copy `.fbworld` v1 archive backed by 64-byte aligned memory.
#[derive(Clone, Debug)]
pub struct FbWorldArchive {
    bytes: AlignedWorldBytes,
    content_sha256: [u8; 32],
    sections: [SectionRange; FBWORLD_SECTION_COUNT],
    header: WorldHeader,
}

impl FbWorldArchive {
    /// Serializes sections into a verified 64-byte aligned `.fbworld` v1 binary archive.
    pub fn build(
        mut header: WorldHeader,
        meshlets: &[MeshletChunk],
        splats: &[GaussianSplatChunk],
        radiance_cells: &[RadianceCell],
        shader_archive: Option<&ShaderArchiveSection>,
        snapshot_meta: Option<&SceneSnapshotMeta>,
    ) -> Result<Self, WorldFormatError> {
        header.meshlet_count = u32::try_from(meshlets.len())
            .map_err(|_| WorldFormatError::SizeOverflow("meshlet_count"))?;
        header.splat_count = u32::try_from(splats.len())
            .map_err(|_| WorldFormatError::SizeOverflow("splat_count"))?;
        header.radiance_cell_count = u32::try_from(radiance_cells.len())
            .map_err(|_| WorldFormatError::SizeOverflow("radiance_cell_count"))?;

        let mut flags = header.feature_flags | FEATURE_SPACEWARP_READY;
        if !meshlets.is_empty() {
            flags |= FEATURE_MESHLETS;
        }
        if !splats.is_empty() {
            flags |= FEATURE_GAUSSIAN_SPLATS;
        }
        if !radiance_cells.is_empty() {
            flags |= FEATURE_RADIANCE_GRID;
        }
        if shader_archive.is_some() {
            flags |= FEATURE_SHADER_ARCHIVE;
        }
        if snapshot_meta.is_some() {
            flags |= FEATURE_SNAPSHOT_COW;
        }
        header.feature_flags = flags;

        let header_json = serde_json::to_vec(&header)
            .map_err(|e| WorldFormatError::InvalidMetadata(e.to_string()))?;

        let mut meshlet_bytes = Vec::with_capacity(
            meshlets
                .len()
                .checked_mul(MESHLET_CHUNK_BYTES)
                .ok_or(WorldFormatError::SizeOverflow("meshlets"))?,
        );
        for m in meshlets {
            m.write_le(&mut meshlet_bytes);
        }

        let mut splat_bytes = Vec::with_capacity(
            splats
                .len()
                .checked_mul(GAUSSIAN_SPLAT_BYTES)
                .ok_or(WorldFormatError::SizeOverflow("gaussian_splats"))?,
        );
        for s in splats {
            s.write_le(&mut splat_bytes);
        }

        let mut radiance_bytes = Vec::with_capacity(
            radiance_cells
                .len()
                .checked_mul(RADIANCE_CELL_BYTES)
                .ok_or(WorldFormatError::SizeOverflow("radiance_cells"))?,
        );
        for r in radiance_cells {
            r.write_le(&mut radiance_bytes);
        }

        let shader_bytes = match shader_archive {
            Some(sec) => serde_json::to_vec(sec)
                .map_err(|e| WorldFormatError::InvalidMetadata(e.to_string()))?,
            None => Vec::new(),
        };
        let snapshot_bytes = match snapshot_meta {
            Some(meta) => serde_json::to_vec(meta)
                .map_err(|e| WorldFormatError::InvalidMetadata(e.to_string()))?,
            None => Vec::new(),
        };

        let payloads: [&[u8]; FBWORLD_SECTION_COUNT] = [
            &header_json,
            &meshlet_bytes,
            &splat_bytes,
            &radiance_bytes,
            &shader_bytes,
            &snapshot_bytes,
        ];

        let mut sections = [SectionRange { offset: 0, len: 0 }; FBWORLD_SECTION_COUNT];
        let mut cursor = FBWORLD_MIN_BYTES;
        for (idx, payload) in payloads.iter().enumerate() {
            cursor = align_up_64(cursor)
                .ok_or(WorldFormatError::SizeOverflow(SECTION_NAMES[idx]))?;
            sections[idx] = SectionRange {
                offset: cursor,
                len: payload.len(),
            };
            cursor = cursor
                .checked_add(payload.len())
                .ok_or(WorldFormatError::SizeOverflow(SECTION_NAMES[idx]))?;
        }
        let total_bytes =
            align_up_64(cursor).ok_or(WorldFormatError::SizeOverflow("total_bytes"))?;

        let mut raw = vec![0u8; total_bytes];
        raw[0..8].copy_from_slice(&FBWORLD_MAGIC);
        raw[8..12].copy_from_slice(&FBWORLD_VERSION.to_le_bytes());
        raw[12..16].copy_from_slice(&flags.to_le_bytes());
        raw[16..24].copy_from_slice(&(total_bytes as u64).to_le_bytes());
        raw[56..60].copy_from_slice(&(FBWORLD_SECTION_COUNT as u32).to_le_bytes());

        for (idx, range) in sections.iter().enumerate() {
            let dir_off = FBWORLD_PREAMBLE_BYTES + idx * 16;
            raw[dir_off..dir_off + 8].copy_from_slice(&(range.offset as u64).to_le_bytes());
            raw[dir_off + 8..dir_off + 16].copy_from_slice(&(range.len as u64).to_le_bytes());
            raw[range.offset..range.offset + range.len].copy_from_slice(payloads[idx]);
        }

        let mut digest = [0u8; 32];
        digest.copy_from_slice(
            ring::digest::digest(&ring::digest::SHA256, &raw[FBWORLD_PREAMBLE_BYTES..]).as_ref(),
        );
        raw[24..56].copy_from_slice(&digest);

        let aligned = AlignedWorldBytes::from_bytes(&raw)?;
        Ok(Self {
            bytes: aligned,
            content_sha256: digest,
            sections,
            header,
        })
    }

    /// Parses and cryptographically verifies a `.fbworld` v1 binary buffer without panicking.
    pub fn from_bytes(raw: &[u8]) -> Result<Self, WorldFormatError> {
        let aligned = AlignedWorldBytes::from_bytes(raw)?;
        Self::from_aligned_bytes(aligned)
    }

    /// Parses and verifies an already 64-byte aligned `.fbworld` buffer with zero extra copy.
    pub fn from_aligned_bytes(bytes: AlignedWorldBytes) -> Result<Self, WorldFormatError> {
        let slice = bytes.as_slice();
        if slice.len() < FBWORLD_MIN_BYTES {
            return Err(WorldFormatError::TooShort {
                expected: FBWORLD_MIN_BYTES,
                actual: slice.len(),
            });
        }
        let mut magic = [0u8; 8];
        magic.copy_from_slice(&slice[0..8]);
        if magic != FBWORLD_MAGIC {
            return Err(WorldFormatError::InvalidMagic(magic));
        }
        let version = read_u32_le(slice, 8).unwrap_or(0);
        if version != FBWORLD_VERSION {
            return Err(WorldFormatError::UnsupportedVersion(version));
        }
        let declared = usize::try_from(read_u64_le(slice, 16).unwrap_or(0))
            .map_err(|_| WorldFormatError::SizeOverflow("declared_len"))?;
        if declared != slice.len() {
            return Err(WorldFormatError::LengthMismatch {
                declared,
                actual: slice.len(),
            });
        }
        let section_count = read_u32_le(slice, 56).unwrap_or(0);
        if section_count as usize != FBWORLD_SECTION_COUNT {
            return Err(WorldFormatError::InvalidSectionCount(section_count));
        }

        let mut expected_digest = [0u8; 32];
        expected_digest.copy_from_slice(&slice[24..56]);
        let mut actual_digest = [0u8; 32];
        actual_digest.copy_from_slice(
            ring::digest::digest(&ring::digest::SHA256, &slice[FBWORLD_PREAMBLE_BYTES..]).as_ref(),
        );
        if actual_digest != expected_digest {
            return Err(WorldFormatError::DigestMismatch {
                expected: hex::encode(expected_digest),
                actual: hex::encode(actual_digest),
            });
        }

        let mut sections = [SectionRange { offset: 0, len: 0 }; FBWORLD_SECTION_COUNT];
        for (idx, slot) in sections.iter_mut().enumerate() {
            let dir_off = FBWORLD_PREAMBLE_BYTES + idx * 16;
            let offset = usize::try_from(read_u64_le(slice, dir_off).unwrap_or(0))
                .map_err(|_| WorldFormatError::SizeOverflow(SECTION_NAMES[idx]))?;
            let len = usize::try_from(read_u64_le(slice, dir_off + 8).unwrap_or(0))
                .map_err(|_| WorldFormatError::SizeOverflow(SECTION_NAMES[idx]))?;
            if offset < FBWORLD_MIN_BYTES || offset % FBWORLD_ALIGNMENT != 0 {
                return Err(WorldFormatError::MisalignedSection {
                    section: SECTION_NAMES[idx],
                    offset,
                });
            }
            let end = offset.checked_add(len).ok_or(WorldFormatError::OutOfBounds {
                section: SECTION_NAMES[idx],
                offset,
                len,
                total: slice.len(),
            })?;
            if end > slice.len() {
                return Err(WorldFormatError::OutOfBounds {
                    section: SECTION_NAMES[idx],
                    offset,
                    len,
                    total: slice.len(),
                });
            }
            *slot = SectionRange { offset, len };
        }

        validate_stride(
            SECTION_NAMES[SECTION_MESHLETS],
            sections[SECTION_MESHLETS].len,
            MESHLET_CHUNK_BYTES,
        )?;
        validate_stride(
            SECTION_NAMES[SECTION_SPLATS],
            sections[SECTION_SPLATS].len,
            GAUSSIAN_SPLAT_BYTES,
        )?;
        validate_stride(
            SECTION_NAMES[SECTION_RADIANCE],
            sections[SECTION_RADIANCE].len,
            RADIANCE_CELL_BYTES,
        )?;

        let hdr_range = sections[SECTION_HEADER];
        let header: WorldHeader =
            serde_json::from_slice(&slice[hdr_range.offset..hdr_range.offset + hdr_range.len])
                .map_err(|e| WorldFormatError::InvalidMetadata(e.to_string()))?;

        Ok(Self {
            bytes,
            content_sha256: expected_digest,
            sections,
            header,
        })
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }

    #[inline]
    pub fn aligned_bytes(&self) -> &AlignedWorldBytes {
        &self.bytes
    }

    #[inline]
    pub fn total_bytes(&self) -> usize {
        self.bytes.len()
    }

    pub fn content_sha256_hex(&self) -> String {
        hex::encode(self.content_sha256)
    }

    #[inline]
    pub fn header(&self) -> &WorldHeader {
        &self.header
    }

    #[inline]
    fn section_slice(&self, idx: usize) -> &[u8] {
        let range = self.sections[idx];
        &self.bytes.as_slice()[range.offset..range.offset + range.len]
    }

    #[inline]
    pub fn meshlet_section_bytes(&self) -> &[u8] {
        self.section_slice(SECTION_MESHLETS)
    }

    #[inline]
    pub fn splat_section_bytes(&self) -> &[u8] {
        self.section_slice(SECTION_SPLATS)
    }

    #[inline]
    pub fn radiance_section_bytes(&self) -> &[u8] {
        self.section_slice(SECTION_RADIANCE)
    }

    #[inline]
    pub fn meshlet_count(&self) -> usize {
        self.meshlet_section_bytes().len() / MESHLET_CHUNK_BYTES
    }

    #[inline]
    pub fn splat_count(&self) -> usize {
        self.splat_section_bytes().len() / GAUSSIAN_SPLAT_BYTES
    }

    #[inline]
    pub fn radiance_cell_count(&self) -> usize {
        self.radiance_section_bytes().len() / RADIANCE_CELL_BYTES
    }

    pub fn meshlet_at(&self, index: usize) -> Option<MeshletChunk> {
        let start = index.checked_mul(MESHLET_CHUNK_BYTES)?;
        let end = start.checked_add(MESHLET_CHUNK_BYTES)?;
        MeshletChunk::read_le(self.meshlet_section_bytes().get(start..end)?)
    }

    pub fn splat_at(&self, index: usize) -> Option<GaussianSplatChunk> {
        let start = index.checked_mul(GAUSSIAN_SPLAT_BYTES)?;
        let end = start.checked_add(GAUSSIAN_SPLAT_BYTES)?;
        GaussianSplatChunk::read_le(self.splat_section_bytes().get(start..end)?)
    }

    pub fn radiance_cell_at(&self, index: usize) -> Option<RadianceCell> {
        let start = index.checked_mul(RADIANCE_CELL_BYTES)?;
        let end = start.checked_add(RADIANCE_CELL_BYTES)?;
        RadianceCell::read_le(self.radiance_section_bytes().get(start..end)?)
    }

    pub fn decode_meshlets(&self) -> Vec<MeshletChunk> {
        self.meshlet_section_bytes()
            .chunks_exact(MESHLET_CHUNK_BYTES)
            .filter_map(MeshletChunk::read_le)
            .collect()
    }

    pub fn decode_splats(&self) -> Vec<GaussianSplatChunk> {
        self.splat_section_bytes()
            .chunks_exact(GAUSSIAN_SPLAT_BYTES)
            .filter_map(GaussianSplatChunk::read_le)
            .collect()
    }

    pub fn decode_radiance_cells(&self) -> Vec<RadianceCell> {
        self.radiance_section_bytes()
            .chunks_exact(RADIANCE_CELL_BYTES)
            .filter_map(RadianceCell::read_le)
            .collect()
    }

    pub fn shader_archive(&self) -> Result<Option<ShaderArchiveSection>, WorldFormatError> {
        let slice = self.section_slice(SECTION_SHADER_ARCHIVE);
        if slice.is_empty() {
            return Ok(None);
        }
        serde_json::from_slice(slice)
            .map(Some)
            .map_err(|e| WorldFormatError::InvalidMetadata(e.to_string()))
    }

    pub fn snapshot_meta(&self) -> Result<Option<SceneSnapshotMeta>, WorldFormatError> {
        let slice = self.section_slice(SECTION_SNAPSHOT_META);
        if slice.is_empty() {
            return Ok(None);
        }
        serde_json::from_slice(slice)
            .map(Some)
            .map_err(|e| WorldFormatError::InvalidMetadata(e.to_string()))
    }
}

#[inline]
fn align_up_64(n: usize) -> Option<usize> {
    let rem = n % FBWORLD_ALIGNMENT;
    if rem == 0 {
        Some(n)
    } else {
        n.checked_add(FBWORLD_ALIGNMENT - rem)
    }
}

fn validate_stride(section: &'static str, len: usize, stride: usize) -> Result<(), WorldFormatError> {
    if len % stride != 0 {
        return Err(WorldFormatError::InvalidStride {
            section,
            len,
            stride,
        });
    }
    Ok(())
}
