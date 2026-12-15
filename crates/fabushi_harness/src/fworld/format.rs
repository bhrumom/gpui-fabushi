//! Locked `FBWLD002` binary ABI constants, header/directory types, material enum,
//! metadata/manifest schemas, and 100%-safe 64-byte-aligned backing buffer.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use super::pod::{
    FWorldCameraKey, FWorldInstance64, FWorldLight, FWorldMeshDesc, FWorldNodeKeyframe,
    FWorldNodeTrackHeader, FWorldVertex24, decode_oct_normal, encode_oct_normal, srgb_u8_to_linear,
};

/// 8-byte file magic for uncompressed `.fworld` v2 payloads.
pub const FBWORLD_MAGIC: &[u8; 8] = b"FBWLD002";
/// Canonical `.fworld` binary format version.
pub const FBWORLD_VERSION: u32 = 2;
/// Fixed header size in bytes (`0..128`).
pub const FBWORLD_HEADER_BYTES: usize = 128;
/// Fixed section directory size in bytes (`128..256`).
pub const FBWORLD_DIR_BYTES: usize = 128;
/// Number of fixed section directory entries (`8 * 16B = 128B`).
pub const FBWORLD_DIR_ENTRY_COUNT: usize = 8;
/// Required alignment (bytes) for every section offset and backing allocation.
pub const FBWORLD_ALIGNMENT: usize = 64;
/// Hard safety cap on decompressed `FBWLD002` payload size (192 MiB).
pub const FBWORLD_MAX_DECOMPRESSED_BYTES: usize = 192 * 1024 * 1024;
/// Hard safety cap on compressed `.fworld` archive size (64 MiB).
pub const FBWORLD_MAX_COMPRESSED_BYTES: usize = 64 * 1024 * 1024;

/// Header flag bit 0: world includes volumetric cloud deck.
pub const FBWORLD_FLAG_HAS_CLOUDS: u32 = 1 << 0;
/// Header flag bit 1: world includes animated water surfaces.
pub const FBWORLD_FLAG_HAS_WATER: u32 = 1 << 1;
/// Header flag bit 2: world includes Great-Turn dual-hemisphere continent flip rig.
pub const FBWORLD_FLAG_HAS_GREAT_TURN: u32 = 1 << 2;
/// Header flag bit 3: world includes animated bullet train / rideable vehicle nodes.
pub const FBWORLD_FLAG_HAS_TRAIN: u32 = 1 << 3;

/// Mesh flag bit 0: render both front and back faces.
pub const MESH_FLAG_DOUBLE_SIDED: u16 = 1 << 0;
/// Mesh flag bit 1: alpha-blended transparent pass.
pub const MESH_FLAG_TRANSPARENT: u16 = 1 << 1;
/// Mesh flag bit 2: additive HDR glow blending.
pub const MESH_FLAG_ADDITIVE: u16 = 1 << 2;
/// Mesh flag bit 3: participates in directional shadow map pass.
pub const MESH_FLAG_CAST_SHADOW: u16 = 1 << 3;
/// Mesh flag bit 4: disable frustum culling for sky/horizon props.
pub const MESH_FLAG_NO_CULL: u16 = 1 << 4;

/// Optional node-track flag bit 0: track responds to Great-Turn phase override.
pub const NODE_TRACK_FLAG_GREAT_TURN: u32 = 1 << 0;
/// Optional node-track flag bit 1: track belongs to a train/vehicle rig.
pub const NODE_TRACK_FLAG_TRAIN: u32 = 1 << 1;
/// Optional node-track flag bit 2: track loops smoothly across `tour_duration_secs`.
pub const NODE_TRACK_FLAG_LOOP: u32 = 1 << 2;

/// Section directory index `[0]`: `FWorldMeshDesc` array (48B stride).
pub const SECTION_MESHES: usize = 0;
/// Section directory index `[1]`: `FWorldVertex24` array (24B stride).
pub const SECTION_VERTICES: usize = 1;
/// Section directory index `[2]`: `u32` index array (4B stride, mesh-local `0..vertex_count`).
pub const SECTION_INDICES: usize = 2;
/// Section directory index `[3]`: `FWorldInstance64` array (64B stride).
pub const SECTION_INSTANCES: usize = 3;
/// Section directory index `[4]`: `FWorldCameraKey` array (40B stride).
pub const SECTION_CAMERA_KEYS: usize = 4;
/// Section directory index `[5]`: `FWorldNodeTrackHeader` (16B) + `FWorldNodeKeyframe` (44B).
pub const SECTION_NODE_TRACKS: usize = 5;
/// Section directory index `[6]`: `FWorldLight` array (32B stride).
pub const SECTION_LIGHTS: usize = 6;
/// Section directory index `[7]`: UTF-8 `FWorldMetaJson`.
pub const SECTION_META_JSON: usize = 7;

/// Total number of canonical material classes (`0..=23`).
pub const MATERIAL_COUNT: usize = 24;

/// Rounds `value` up to the nearest multiple of `64` bytes (saturating on overflow).
#[inline]
pub const fn align_up_64(value: usize) -> usize {
    let rem = value % FBWORLD_ALIGNMENT;
    if rem == 0 {
        value
    } else {
        value.saturating_add(FBWORLD_ALIGNMENT - rem)
    }
}

/// Errors returned while decoding, validating, encoding, or caching `.fworld` v2 archives.
#[derive(Debug, Error)]
pub enum FWorldError {
    #[error("truncated FBWLD002 header/directory: expected at least {expected} bytes, got {actual}")]
    TruncatedHeader { expected: usize, actual: usize },
    #[error("invalid FBWLD002 magic header")]
    InvalidMagic,
    #[error("unsupported .fworld version {0} (expected {FBWORLD_VERSION})")]
    UnsupportedVersion(u32),
    #[error("invalid .fworld header field: {0}")]
    InvalidHeader(&'static str),
    #[error("section [{section}] offset {offset} is not 64-byte aligned")]
    InvalidAlignment { section: usize, offset: u64 },
    #[error("section [{section}] range {offset}..+{byte_len} exceeds payload length {payload_len}")]
    OutOfBounds {
        section: usize,
        offset: u64,
        byte_len: u64,
        payload_len: usize,
    },
    #[error("section [{section}] byte length {actual} does not match expected {expected}")]
    SectionSizeMismatch {
        section: usize,
        expected: u64,
        actual: u64,
    },
    #[error("FBWLD002 SHA-256 verification failed: expected {expected}, computed {actual}")]
    Sha256Mismatch { expected: String, actual: String },
    #[error("decompressed .fworld payload exceeds {limit} byte limit")]
    DecompressedTooLarge { limit: usize },
    #[error("compressed .fworld archive exceeds {limit} byte limit")]
    CompressedTooLarge { limit: usize },
    #[error("zstd codec error: {0}")]
    Zstd(String),
    #[error("invalid UTF-8 in meta_json section: {0}")]
    InvalidUtf8(String),
    #[error("invalid meta_json payload: {0}")]
    InvalidMetaJson(String),
    #[error("out-of-range table index: {0}")]
    InvalidIndex(String),
    #[error("invalid world slug `{0}`")]
    InvalidSlug(String),
    #[error("world `{0}` not found")]
    NotFound(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Canonical 24-class `.fworld` PBR / procedural material identifier (`0..=23`).
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FWorldMaterialId {
    Base = 0,
    Iron = 1,
    Cloth = 2,
    Wood = 3,
    Lit = 4,
    Leaf = 5,
    Glass = 6,
    Terrain = 7,
    Stone = 8,
    Wet = 9,
    Sand = 10,
    Water = 11,
    Foam = 12,
    Tile = 13,
    Marble = 14,
    Brick = 15,
    Asphalt = 16,
    Snow = 17,
    Town = 18,
    Lava = 19,
    Mist = 20,
    Whale = 21,
    Train = 22,
    SkyProp = 23,
}

impl FWorldMaterialId {
    #[inline]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    #[inline]
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            0 => Some(Self::Base),
            1 => Some(Self::Iron),
            2 => Some(Self::Cloth),
            3 => Some(Self::Wood),
            4 => Some(Self::Lit),
            5 => Some(Self::Leaf),
            6 => Some(Self::Glass),
            7 => Some(Self::Terrain),
            8 => Some(Self::Stone),
            9 => Some(Self::Wet),
            10 => Some(Self::Sand),
            11 => Some(Self::Water),
            12 => Some(Self::Foam),
            13 => Some(Self::Tile),
            14 => Some(Self::Marble),
            15 => Some(Self::Brick),
            16 => Some(Self::Asphalt),
            17 => Some(Self::Snow),
            18 => Some(Self::Town),
            19 => Some(Self::Lava),
            20 => Some(Self::Mist),
            21 => Some(Self::Whale),
            22 => Some(Self::Train),
            23 => Some(Self::SkyProp),
            _ => None,
        }
    }

    #[inline]
    pub const fn from_u16_lossy(raw: u16) -> Self {
        match Self::from_u16(raw) {
            Some(m) => m,
            None => Self::Base,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Base => "Base",
            Self::Iron => "Iron",
            Self::Cloth => "Cloth",
            Self::Wood => "Wood",
            Self::Lit => "Lit",
            Self::Leaf => "Leaf",
            Self::Glass => "Glass",
            Self::Terrain => "Terrain",
            Self::Stone => "Stone",
            Self::Wet => "Wet",
            Self::Sand => "Sand",
            Self::Water => "Water",
            Self::Foam => "Foam",
            Self::Tile => "Tile",
            Self::Marble => "Marble",
            Self::Brick => "Brick",
            Self::Asphalt => "Asphalt",
            Self::Snow => "Snow",
            Self::Town => "Town",
            Self::Lava => "Lava",
            Self::Mist => "Mist",
            Self::Whale => "Whale",
            Self::Train => "Train",
            Self::SkyProp => "SkyProp",
        }
    }
}

/// Decoded 128-byte `FBWLD002` binary header (`0..128`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FWorldHeader {
    pub version: u32,
    pub flags: u32,
    pub payload_sha256: [u8; 32],
    pub num_nodes: u32,
    pub num_meshes: u32,
    pub num_vertices: u32,
    pub num_indices: u32,
    pub num_instances: u32,
    pub num_camera_keys: u32,
    pub num_node_anim_tracks: u32,
    pub num_lights: u32,
    pub tour_duration_secs: f32,
    pub sun_dir: [f32; 3],
    pub sky_zenith_rgb: [f32; 3],
    pub sky_horizon_rgb: [f32; 3],
    pub fog_density: f32,
    pub meta_json_len: u32,
}

impl FWorldHeader {
    pub fn from_le_bytes(buf: &[u8]) -> Result<Self, FWorldError> {
        if buf.len() < FBWORLD_HEADER_BYTES {
            return Err(FWorldError::TruncatedHeader {
                expected: FBWORLD_HEADER_BYTES,
                actual: buf.len(),
            });
        }
        if &buf[0..8] != FBWORLD_MAGIC {
            return Err(FWorldError::InvalidMagic);
        }
        let version = read_u32_le(buf, 8);
        if version != FBWORLD_VERSION {
            return Err(FWorldError::UnsupportedVersion(version));
        }
        let mut payload_sha256 = [0u8; 32];
        payload_sha256.copy_from_slice(&buf[16..48]);
        Ok(Self {
            version,
            flags: read_u32_le(buf, 12),
            payload_sha256,
            num_nodes: read_u32_le(buf, 48),
            num_meshes: read_u32_le(buf, 52),
            num_vertices: read_u32_le(buf, 56),
            num_indices: read_u32_le(buf, 60),
            num_instances: read_u32_le(buf, 64),
            num_camera_keys: read_u32_le(buf, 68),
            num_node_anim_tracks: read_u32_le(buf, 72),
            num_lights: read_u32_le(buf, 76),
            tour_duration_secs: read_f32_le(buf, 80),
            sun_dir: [
                read_f32_le(buf, 84),
                read_f32_le(buf, 88),
                read_f32_le(buf, 92),
            ],
            sky_zenith_rgb: [
                read_f32_le(buf, 96),
                read_f32_le(buf, 100),
                read_f32_le(buf, 104),
            ],
            sky_horizon_rgb: [
                read_f32_le(buf, 108),
                read_f32_le(buf, 112),
                read_f32_le(buf, 116),
            ],
            fog_density: read_f32_le(buf, 120),
            meta_json_len: read_u32_le(buf, 124),
        })
    }

    pub fn write_le_bytes(&self, out: &mut [u8]) {
        debug_assert!(out.len() >= FBWORLD_HEADER_BYTES);
        out[0..8].copy_from_slice(FBWORLD_MAGIC);
        write_u32_le(out, 8, self.version);
        write_u32_le(out, 12, self.flags);
        out[16..48].copy_from_slice(&self.payload_sha256);
        write_u32_le(out, 48, self.num_nodes);
        write_u32_le(out, 52, self.num_meshes);
        write_u32_le(out, 56, self.num_vertices);
        write_u32_le(out, 60, self.num_indices);
        write_u32_le(out, 64, self.num_instances);
        write_u32_le(out, 68, self.num_camera_keys);
        write_u32_le(out, 72, self.num_node_anim_tracks);
        write_u32_le(out, 76, self.num_lights);
        write_f32_le(out, 80, self.tour_duration_secs);
        write_f32_le(out, 84, self.sun_dir[0]);
        write_f32_le(out, 88, self.sun_dir[1]);
        write_f32_le(out, 92, self.sun_dir[2]);
        write_f32_le(out, 96, self.sky_zenith_rgb[0]);
        write_f32_le(out, 100, self.sky_zenith_rgb[1]);
        write_f32_le(out, 104, self.sky_zenith_rgb[2]);
        write_f32_le(out, 108, self.sky_horizon_rgb[0]);
        write_f32_le(out, 112, self.sky_horizon_rgb[1]);
        write_f32_le(out, 116, self.sky_horizon_rgb[2]);
        write_f32_le(out, 120, self.fog_density);
        write_u32_le(out, 124, self.meta_json_len);
    }

    #[inline]
    pub const fn has_clouds(&self) -> bool {
        (self.flags & FBWORLD_FLAG_HAS_CLOUDS) != 0
    }

    #[inline]
    pub const fn has_water(&self) -> bool {
        (self.flags & FBWORLD_FLAG_HAS_WATER) != 0
    }

    #[inline]
    pub const fn has_great_turn(&self) -> bool {
        (self.flags & FBWORLD_FLAG_HAS_GREAT_TURN) != 0
    }

    #[inline]
    pub const fn has_train(&self) -> bool {
        (self.flags & FBWORLD_FLAG_HAS_TRAIN) != 0
    }
}

/// 16-byte section directory entry inside `128..256`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FWorldSectionEntry {
    pub offset: u64,
    pub byte_len: u64,
}

impl FWorldSectionEntry {
    pub const BYTE_SIZE: usize = 16;

    #[inline]
    pub fn from_le_bytes(buf: &[u8]) -> Self {
        Self {
            offset: read_u64_le(buf, 0),
            byte_len: read_u64_le(buf, 8),
        }
    }

    #[inline]
    pub fn write_le_bytes(&self, out: &mut [u8]) {
        write_u64_le(out, 0, self.offset);
        write_u64_le(out, 8, self.byte_len);
    }
}

const _: () = assert!(std::mem::size_of::<FWorldSectionEntry>() == 16);

/// Named camera landmark bookmark embedded inside `FWorldMetaJson`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FWorldBookmark {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default, alias = "t")]
    pub t_secs: f32,
    #[serde(default)]
    pub pos: [f32; 3],
    #[serde(default)]
    pub target: Option<[f32; 3]>,
    #[serde(default)]
    pub quat: Option<[f32; 4]>,
    #[serde(default, alias = "fov")]
    pub fov_deg: Option<f32>,
}

/// Embedded JSON metadata (`SECTION_META_JSON`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FWorldMetaJson {
    #[serde(default)]
    pub slug: String,
    #[serde(default, alias = "appId")]
    pub app_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, alias = "sourceFappSha256")]
    pub source_fapp_sha256: String,
    #[serde(default)]
    pub fog_rgb: [f32; 3],
    #[serde(default)]
    pub water_rgb: [f32; 3],
    #[serde(default)]
    pub cloud_altitude: f32,
    #[serde(default)]
    pub bookmarks: Vec<FWorldBookmark>,
    #[serde(default)]
    pub extracted_mesh_count: u64,
    #[serde(default)]
    pub extracted_tri_count: u64,
    #[serde(default)]
    pub extracted_instance_count: u64,
    #[serde(default)]
    pub unique_color_buckets: u64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Single entry in `assets/market_worlds/manifest.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FWorldManifestEntry {
    pub slug: String,
    #[serde(default, alias = "appId")]
    pub app_id: String,
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default, alias = "sizeBytes")]
    pub size_bytes: u64,
    #[serde(default, alias = "uncompressedBytes")]
    pub uncompressed_bytes: u64,
    #[serde(default)]
    pub meshes: u32,
    #[serde(default)]
    pub vertices: u32,
    #[serde(default)]
    pub indices: u32,
    #[serde(default)]
    pub instances: u32,
    #[serde(default, alias = "dynamicTracks")]
    pub dynamic_tracks: u32,
    #[serde(default, alias = "cameraKeys")]
    pub camera_keys: u32,
    #[serde(default, alias = "tourDurationSecs")]
    pub tour_duration_secs: f32,
}

/// Parsed `assets/market_worlds/manifest.json` index.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FWorldManifest {
    #[serde(default)]
    pub schema: String,
    #[serde(default)]
    pub version: u32,
    #[serde(default, alias = "entries", alias = "packages")]
    pub worlds: Vec<FWorldManifestEntry>,
}

impl FWorldManifest {
    /// Parses a manifest from JSON bytes (supporting both object `{ "worlds": [...] }` and array `[...]`).
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, FWorldError> {
        let trimmed = std::str::from_utf8(bytes)
            .map_err(|e| FWorldError::InvalidUtf8(e.to_string()))?
            .trim();
        if trimmed.starts_with('[') {
            let worlds: Vec<FWorldManifestEntry> = serde_json::from_str(trimmed)
                .map_err(|e| FWorldError::InvalidMetaJson(e.to_string()))?;
            Ok(Self {
                schema: "fabushi.market-worlds-manifest/v1".to_string(),
                version: FBWORLD_VERSION,
                worlds,
            })
        } else {
            serde_json::from_str(trimmed).map_err(|e| FWorldError::InvalidMetaJson(e.to_string()))
        }
    }
}

/// 100%-safe 64-byte-aligned owned byte buffer suitable for zero-copy Metal `MTLBuffer` upload.
///
/// Allocates a fixed-address `Box<[u8]>` with `<= 63` bytes of leading alignment padding so
/// `self.as_ptr() as usize % 64 == 0` is invariant across moves and clones without `unsafe`.
pub struct AlignedWorldBytes {
    backing: Box<[u8]>,
    lead_pad: usize,
    len: usize,
}

impl AlignedWorldBytes {
    /// Allocates a zero-initialized buffer of `len` bytes aligned to `FBWORLD_ALIGNMENT` (64B).
    pub fn new_zeroed(len: usize) -> Self {
        let alloc_len = len.saturating_add(FBWORLD_ALIGNMENT);
        let backing = vec![0u8; alloc_len].into_boxed_slice();
        let addr = backing.as_ptr() as usize;
        let lead_pad = (FBWORLD_ALIGNMENT - (addr % FBWORLD_ALIGNMENT)) % FBWORLD_ALIGNMENT;
        Self {
            backing,
            lead_pad,
            len,
        }
    }

    /// Copies `src` into a freshly allocated 64-byte-aligned backing buffer.
    pub fn from_slice(src: &[u8]) -> Self {
        let mut aligned = Self::new_zeroed(src.len());
        aligned.as_mut_slice().copy_from_slice(src);
        aligned
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.backing[self.lead_pad..self.lead_pad + self.len]
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.backing[self.lead_pad..self.lead_pad + self.len]
    }

    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.as_slice().as_ptr()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn is_aligned_64(&self) -> bool {
        (self.as_ptr() as usize) % FBWORLD_ALIGNMENT == 0
    }

    #[inline]
    pub fn allocated_bytes(&self) -> usize {
        self.backing.len()
    }
}

impl Clone for AlignedWorldBytes {
    fn clone(&self) -> Self {
        Self::from_slice(self.as_slice())
    }
}

impl PartialEq for AlignedWorldBytes {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for AlignedWorldBytes {}

impl fmt::Debug for AlignedWorldBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlignedWorldBytes")
            .field("len", &self.len)
            .field("aligned_64", &self.is_aligned_64())
            .finish()
    }
}

#[inline]
pub(crate) fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
pub(crate) fn read_i16_le(buf: &[u8], off: usize) -> i16 {
    i16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
pub(crate) fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
pub(crate) fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

#[inline]
pub(crate) fn read_f32_le(buf: &[u8], off: usize) -> f32 {
    f32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
pub(crate) fn write_u16_le(out: &mut [u8], off: usize, v: u16) {
    out[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) fn write_i16_le(out: &mut [u8], off: usize, v: i16) {
    out[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) fn write_u32_le(out: &mut [u8], off: usize, v: u32) {
    out[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) fn write_u64_le(out: &mut [u8], off: usize, v: u64) {
    out[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

#[inline]
pub(crate) fn write_f32_le(out: &mut [u8], off: usize, v: f32) {
    out[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
