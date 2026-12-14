//! Canonical `.fbscene` v1 binary format, safe 64-byte aligned zero-copy backing buffer,
//! 32-byte packed GPU vertices, 64-byte GPU instance records, and pre-baked mipmapped textures.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use super::tour_spline::{
    CameraPose, CameraTourKeyframe, CameraTourSpline, PoseDelta, look_at_rh_quat, normalize_quat,
    quat_dot, quat_slerp_shortest,
};

/// 8-byte file magic identifying a Fabushi Native 3D `.fbscene` v1 bundle.
pub const FBSCENE_MAGIC: &[u8; 8] = b"FBSCN001";
/// Binary container format version.
pub const FBSCENE_FORMAT_VERSION: u32 = 1;
/// Mandatory cache-line / GPU buffer alignment in bytes for header and all sections.
pub const FBSCENE_ALIGNMENT: usize = 64;
/// Fixed file header size in bytes (2 x 64-byte cache lines).
pub const FBSCENE_HEADER_BYTES: usize = 128;

pub const FBSCENE_FLAG_HAS_TEXTURES: u32 = 1 << 0;
pub const FBSCENE_FLAG_HAS_LIGHT_GRID: u32 = 1 << 1;
pub const FBSCENE_FLAG_HAS_GREAT_TURN: u32 = 1 << 2;
pub const FBSCENE_FLAG_TOUR_LOOPS: u32 = 1 << 3;

/// Hard safety cap on a single `.fbscene` payload (`64 MiB`).
pub const MAX_FBSCENE_BUNDLE_BYTES: usize = 64 * 1024 * 1024;

pub const LOD_MASK_NEAR: u8 = 0b001;
pub const LOD_MASK_MID: u8 = 0b010;
pub const LOD_MASK_FAR: u8 = 0b100;
pub const LOD_MASK_ALL: u8 = 0b111;

/// Errors raised while encoding, validating, parsing, or caching `.fbscene` bundles.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SceneBundleError {
    #[error("invalid alignment `{0}` (must be a non-zero power of two >= 64)")]
    InvalidAlignment(usize),
    #[error("scene bundle truncated: got {actual} bytes, need at least {expected}")]
    Truncated { actual: usize, expected: usize },
    #[error("scene bundle exceeds maximum size ({actual} > {max} bytes)")]
    BundleTooLarge { actual: usize, max: usize },
    #[error("invalid .fbscene magic header")]
    BadMagic,
    #[error("unsupported .fbscene version {0} (expected {FBSCENE_FORMAT_VERSION})")]
    UnsupportedVersion(u32),
    #[error("unaligned section or buffer offset {offset} (must be multiple of {FBSCENE_ALIGNMENT})")]
    UnalignedOffset { offset: usize },
    #[error("corrupt section bounds: kind={kind} offset={offset} len={len} total={total}")]
    SectionOutOfBounds {
        kind: u32,
        offset: usize,
        len: usize,
        total: usize,
    },
    #[error("section payload SHA-256 integrity check failed")]
    Sha256Mismatch,
    #[error("missing required .fbscene section `{0}`")]
    MissingSection(&'static str),
    #[error("malformed section `{section}`: {detail}")]
    MalformedSection {
        section: &'static str,
        detail: String,
    },
    #[error("invalid scene cache key `{key}`: {reason}")]
    InvalidCacheKey { key: String, reason: String },
    #[error("scene I/O error: {0}")]
    Io(String),
}

/// Safe 64-byte-aligned (or custom power-of-two UMA page-aligned) immutable byte buffer
/// built with pure safe pointer-address arithmetic (`zero unsafe`), ready for zero-copy
/// Metal `newBufferWithBytesNoCopy` / shared UMA buffer binding.
#[derive(Clone)]
pub struct AlignedSceneBytes {
    backing: Arc<Box<[u8]>>,
    start: usize,
    len: usize,
    padded_len: usize,
    alignment: usize,
}

impl std::fmt::Debug for AlignedSceneBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlignedSceneBytes")
            .field("len", &self.len)
            .field("padded_len", &self.padded_len)
            .field("alignment", &self.alignment)
            .field("aligned_64", &self.is_aligned_to(FBSCENE_ALIGNMENT))
            .finish()
    }
}

impl PartialEq for AlignedSceneBytes {
    fn eq(&self, other: &Self) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl Eq for AlignedSceneBytes {}

impl AlignedSceneBytes {
    /// Copies `src` into a fresh heap buffer guaranteed to start at a 64-byte aligned address
    /// with 64-byte zero-padded tail length.
    pub fn from_slice(src: &[u8]) -> Self {
        Self::with_alignment(src, FBSCENE_ALIGNMENT)
            .expect("FBSCENE_ALIGNMENT is a valid power of two")
    }

    /// Copies `src` into an immutable heap buffer aligned to `alignment` (must be power of two `>= 64`,
    /// e.g. `64` for cache-line alignment or `4096` / `16384` for Apple Silicon Metal VM pages).
    pub fn with_alignment(src: &[u8], alignment: usize) -> Result<Self, SceneBundleError> {
        if alignment < FBSCENE_ALIGNMENT || !alignment.is_power_of_two() {
            return Err(SceneBundleError::InvalidAlignment(alignment));
        }
        let len = src.len();
        let padded_len = align_up(len, alignment);
        let alloc_len = padded_len.saturating_add(alignment);
        let mut boxed = vec![0u8; alloc_len].into_boxed_slice();
        let base_addr = boxed.as_ptr() as usize;
        let mask = alignment - 1;
        let start = (alignment - (base_addr & mask)) & mask;
        boxed[start..start + len].copy_from_slice(src);
        let backing = Arc::new(boxed);
        let out = Self {
            backing,
            start,
            len,
            padded_len,
            alignment,
        };
        debug_assert!(out.is_aligned_to(alignment));
        Ok(out)
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.backing[self.start..self.start + self.len]
    }

    /// Returns the aligned byte slice including zero-padded tail up to `alignment` multiple
    /// (required by Metal `newBufferWithBytesNoCopy` when `alignment == page_size`).
    #[inline]
    pub fn as_aligned_padded_bytes(&self) -> &[u8] {
        &self.backing[self.start..self.start + self.padded_len]
    }

    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.as_bytes().as_ptr()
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
    pub fn padded_len(&self) -> usize {
        self.padded_len
    }

    #[inline]
    pub fn alignment(&self) -> usize {
        self.alignment
    }

    #[inline]
    pub fn is_aligned_to(&self, align: usize) -> bool {
        align.is_power_of_two() && (self.as_ptr() as usize) & (align - 1) == 0
    }

    /// Borrows a sub-slice `[offset..offset + len]` verifying `offset % 64 == 0` so the
    /// returned sub-slice pointer is also 64-byte aligned in memory.
    pub fn slice_aligned(&self, offset: usize, len: usize) -> Result<&[u8], SceneBundleError> {
        if offset % FBSCENE_ALIGNMENT != 0 {
            return Err(SceneBundleError::UnalignedOffset { offset });
        }
        let end = offset.checked_add(len).ok_or(SceneBundleError::SectionOutOfBounds {
            kind: 0,
            offset,
            len,
            total: self.len,
        })?;
        if end > self.len {
            return Err(SceneBundleError::SectionOutOfBounds {
                kind: 0,
                offset,
                len,
                total: self.len,
            });
        }
        Ok(&self.as_bytes()[offset..end])
    }
}

#[inline]
pub const fn align_up(value: usize, align: usize) -> usize {
    let mask = align - 1;
    (value + mask) & !mask
}

/// Discriminant for `.fbscene` v1 binary sections.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SceneSectionKind {
    MetadataJson = 1,
    Vertices = 2,
    Indices = 3,
    Instances = 4,
    Textures = 5,
    CameraTour = 6,
    SpatialLightGrid = 7,
}

impl SceneSectionKind {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::MetadataJson),
            2 => Some(Self::Vertices),
            3 => Some(Self::Indices),
            4 => Some(Self::Instances),
            5 => Some(Self::Textures),
            6 => Some(Self::CameraTour),
            7 => Some(Self::SpatialLightGrid),
            _ => None,
        }
    }
}

/// 32-byte section directory entry inside `.fbscene`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionDirectoryEntry {
    pub kind: SceneSectionKind,
    pub element_stride: u32,
    pub byte_offset: u64,
    pub byte_len: u64,
    pub element_count: u64,
}

impl SectionDirectoryEntry {
    pub const BYTE_LEN: usize = 32;

    pub fn to_le_bytes(self) -> [u8; Self::BYTE_LEN] {
        let mut out = [0u8; Self::BYTE_LEN];
        out[0..4].copy_from_slice(&(self.kind as u32).to_le_bytes());
        out[4..8].copy_from_slice(&self.element_stride.to_le_bytes());
        out[8..16].copy_from_slice(&self.byte_offset.to_le_bytes());
        out[16..24].copy_from_slice(&self.byte_len.to_le_bytes());
        out[24..32].copy_from_slice(&self.element_count.to_le_bytes());
        out
    }
}

/// Shading material classification shared by packed vertices, submeshes, and GPU compute culling.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MaterialKind {
    Terrain = 0,
    RockCliff = 1,
    Architecture = 2,
    Foliage = 3,
    Water = 4,
    ViaductSteel = 5,
    BulletTrainBody = 6,
    BulletTrainGlass = 7,
    WhaleSkin = 8,
    CloudVolume = 9,
    EmissiveLamp = 10,
    SnowIce = 11,
}

impl MaterialKind {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Terrain,
            1 => Self::RockCliff,
            2 => Self::Architecture,
            3 => Self::Foliage,
            4 => Self::Water,
            5 => Self::ViaductSteel,
            6 => Self::BulletTrainBody,
            7 => Self::BulletTrainGlass,
            8 => Self::WhaleSkin,
            9 => Self::CloudVolume,
            10 => Self::EmissiveLamp,
            _ => Self::SnowIce,
        }
    }
}

/// 32-byte cache-friendly packed GPU vertex (`size_of == 32`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PackedVertex32 {
    pub pos: [f32; 3],
    pub oct_normal_snorm16: [i16; 2],
    pub uv_f16_or_unorm16: [u16; 2],
    pub albedo_rgba8: [u8; 4],
    /// `[roughness_unorm8, metallic_unorm8, ao_unorm8, material_kind_u8]`.
    pub rough_metal_ao_mat: [u8; 4],
    pub pad: u32,
}

impl PackedVertex32 {
    pub const BYTE_LEN: usize = 32;

    pub fn new(
        pos: [f32; 3],
        normal: [f32; 3],
        uv: [f32; 2],
        albedo_rgba8: [u8; 4],
        roughness: f32,
        metallic: f32,
        ao: f32,
        material: MaterialKind,
    ) -> Self {
        Self {
            pos,
            oct_normal_snorm16: encode_oct_normal(normal),
            uv_f16_or_unorm16: encode_uv_unorm16(uv),
            albedo_rgba8,
            rough_metal_ao_mat: [
                unorm8(roughness),
                unorm8(metallic),
                unorm8(ao),
                material as u8,
            ],
            pad: 0,
        }
    }

    pub fn decoded_normal(&self) -> [f32; 3] {
        decode_oct_normal(self.oct_normal_snorm16)
    }

    pub fn decoded_uv(&self) -> [f32; 2] {
        decode_uv_unorm16(self.uv_f16_or_unorm16)
    }

    pub fn to_le_bytes(self) -> [u8; Self::BYTE_LEN] {
        let mut out = [0u8; Self::BYTE_LEN];
        out[0..4].copy_from_slice(&self.pos[0].to_le_bytes());
        out[4..8].copy_from_slice(&self.pos[1].to_le_bytes());
        out[8..12].copy_from_slice(&self.pos[2].to_le_bytes());
        out[12..14].copy_from_slice(&self.oct_normal_snorm16[0].to_le_bytes());
        out[14..16].copy_from_slice(&self.oct_normal_snorm16[1].to_le_bytes());
        out[16..18].copy_from_slice(&self.uv_f16_or_unorm16[0].to_le_bytes());
        out[18..20].copy_from_slice(&self.uv_f16_or_unorm16[1].to_le_bytes());
        out[20..24].copy_from_slice(&self.albedo_rgba8);
        out[24..28].copy_from_slice(&self.rough_metal_ao_mat);
        out[28..32].copy_from_slice(&self.pad.to_le_bytes());
        out
    }

    pub fn from_le_bytes(b: &[u8; Self::BYTE_LEN]) -> Self {
        Self {
            pos: [
                f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                f32::from_le_bytes([b[4], b[5], b[6], b[7]]),
                f32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            ],
            oct_normal_snorm16: [
                i16::from_le_bytes([b[12], b[13]]),
                i16::from_le_bytes([b[14], b[15]]),
            ],
            uv_f16_or_unorm16: [
                u16::from_le_bytes([b[16], b[17]]),
                u16::from_le_bytes([b[18], b[19]]),
            ],
            albedo_rgba8: [b[20], b[21], b[22], b[23]],
            rough_metal_ao_mat: [b[24], b[25], b[26], b[27]],
            pad: u32::from_le_bytes([b[28], b[29], b[30], b[31]]),
        }
    }
}

/// 64-byte GPU instance record (`size_of == 64`, 1 record per cache line) consumed directly by
/// Metal compute frustum/LOD culling and instanced draw calls.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InstanceBatchRecord {
    /// Row-major 3x4 affine transform `[m00, m01, m02, tx, m10, m11, m12, ty, m20, m21, m22, tz]`.
    pub model_cols_3x4: [f32; 12],
    pub color_rgba8: [u8; 4],
    pub uniform_scale: f32,
    pub bounding_radius: f32,
    pub mesh_id: u16,
    pub material_kind: u8,
    pub lod_mask: u8,
}

impl InstanceBatchRecord {
    pub const BYTE_LEN: usize = 64;

    /// Builds an instance record from translation, Y-yaw & Z-roll angles (radians), non-uniform scale,
    /// RGBA8 tint, mesh ID, material kind, LOD mask, and world bounding sphere radius.
    pub fn from_trs(
        translation: [f32; 3],
        yaw_y_rad: f32,
        roll_z_rad: f32,
        scale: [f32; 3],
        color_rgba8: [u8; 4],
        mesh_id: u16,
        material: MaterialKind,
        lod_mask: u8,
        local_bounding_radius: f32,
    ) -> Self {
        let (sy, cy) = yaw_y_rad.sin_cos();
        let (sz, cz) = roll_z_rad.sin_cos();
        // R = Ry(yaw) * Rz(roll), then columns scaled by (sx, sy_s, sz_s).
        let r00 = cy * cz * scale[0];
        let r01 = -cy * sz * scale[1];
        let r02 = sy * scale[2];
        let r10 = sz * scale[0];
        let r11 = cz * scale[1];
        let r12 = 0.0;
        let r20 = -sy * cz * scale[0];
        let r21 = sy * sz * scale[1];
        let r22 = cy * scale[2];
        let max_scale = scale[0].abs().max(scale[1].abs()).max(scale[2].abs());
        Self {
            model_cols_3x4: [
                r00,
                r01,
                r02,
                translation[0],
                r10,
                r11,
                r12,
                translation[1],
                r20,
                r21,
                r22,
                translation[2],
            ],
            color_rgba8,
            uniform_scale: max_scale,
            bounding_radius: local_bounding_radius * max_scale,
            mesh_id,
            material_kind: material as u8,
            lod_mask,
        }
    }

    #[inline]
    pub fn translation(&self) -> [f32; 3] {
        [
            self.model_cols_3x4[3],
            self.model_cols_3x4[7],
            self.model_cols_3x4[11],
        ]
    }

    /// Unpacks linear `[r, g, b, uniform_scale]` in `[0.0, 1.0]` + scale.
    #[inline]
    pub fn color_rgb_scale(&self) -> [f32; 4] {
        [
            f32::from(self.color_rgba8[0]) / 255.0,
            f32::from(self.color_rgba8[1]) / 255.0,
            f32::from(self.color_rgba8[2]) / 255.0,
            self.uniform_scale,
        ]
    }

    #[inline]
    pub fn transform_point(&self, p: [f32; 3]) -> [f32; 3] {
        let m = &self.model_cols_3x4;
        [
            m[0] * p[0] + m[1] * p[1] + m[2] * p[2] + m[3],
            m[4] * p[0] + m[5] * p[1] + m[6] * p[2] + m[7],
            m[8] * p[0] + m[9] * p[1] + m[10] * p[2] + m[11],
        ]
    }

    #[inline]
    pub fn to_col_major_4x4(&self) -> [f32; 16] {
        let m = &self.model_cols_3x4;
        [
            m[0], m[4], m[8], 0.0, m[1], m[5], m[9], 0.0, m[2], m[6], m[10], 0.0, m[3], m[7],
            m[11], 1.0,
        ]
    }

    pub fn to_le_bytes(self) -> [u8; Self::BYTE_LEN] {
        let mut out = [0u8; Self::BYTE_LEN];
        for (i, v) in self.model_cols_3x4.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        out[48..52].copy_from_slice(&self.color_rgba8);
        out[52..56].copy_from_slice(&self.uniform_scale.to_le_bytes());
        out[56..60].copy_from_slice(&self.bounding_radius.to_le_bytes());
        out[60..62].copy_from_slice(&self.mesh_id.to_le_bytes());
        out[62] = self.material_kind;
        out[63] = self.lod_mask;
        out
    }

    pub fn from_le_bytes(b: &[u8; Self::BYTE_LEN]) -> Self {
        let mut model_cols_3x4 = [0.0f32; 12];
        for (i, slot) in model_cols_3x4.iter_mut().enumerate() {
            let o = i * 4;
            *slot = f32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        }
        Self {
            model_cols_3x4,
            color_rgba8: [b[48], b[49], b[50], b[51]],
            uniform_scale: f32::from_le_bytes([b[52], b[53], b[54], b[55]]),
            bounding_radius: f32::from_le_bytes([b[56], b[57], b[58], b[59]]),
            mesh_id: u16::from_le_bytes([b[60], b[61]]),
            material_kind: b[62],
            lod_mask: b[63],
        }
    }
}

/// Pre-baked texture asset role inside [`BakedTextureSection`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BakedTextureKind {
    /// Tileable 4-channel 2D Perlin/Worley procedural `seed_tex` with full mip chain.
    SeedNoise2D = 0,
    /// 3D volumetric cloud noise `cumulus_3d` packed as a mipmapped 2D volume slice atlas.
    CumulusVolume3DAtlas = 1,
    /// Distant terrain baked albedo + normal/roughness LOD tile with mip chain.
    TerrainAlbedoNormalLod = 2,
    /// Distant architecture facade/roof/window baked albedo + normal LOD tile with mip chain.
    ArchitectureAlbedoNormalLod = 3,
}

impl BakedTextureKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::SeedNoise2D),
            1 => Some(Self::CumulusVolume3DAtlas),
            2 => Some(Self::TerrainAlbedoNormalLod),
            3 => Some(Self::ArchitectureAlbedoNormalLod),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BakedTexelFormat {
    Rgba8Unorm = 0,
    Rgba8Srgb = 1,
}

impl BakedTexelFormat {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Rgba8Unorm),
            1 => Some(Self::Rgba8Srgb),
            _ => None,
        }
    }
}

/// 128-byte binary texture header inside `.fbscene` `Textures` section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BakedTextureDescriptor {
    pub kind: BakedTextureKind,
    pub format: BakedTexelFormat,
    pub mip_count: u16,
    pub width: u16,
    pub height: u16,
    pub depth_or_slices: u16,
    pub atlas_cols: u8,
    pub atlas_rows: u8,
    /// 64-byte-aligned offset relative to the start of the `Textures` section.
    pub rel_data_offset: u32,
    pub total_texel_bytes: u32,
    pub mip_rel_offsets: [u32; 12],
    pub mip_byte_lens: [u32; 12],
}

impl BakedTextureDescriptor {
    pub const BYTE_LEN: usize = 128;
}

/// Owned mipmapped texture entry produced during offline baking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BakedTextureImage {
    pub kind: BakedTextureKind,
    pub format: BakedTexelFormat,
    pub width: u16,
    pub height: u16,
    pub depth_or_slices: u16,
    pub atlas_cols: u8,
    pub atlas_rows: u8,
    /// Mip levels from `mip 0` (`width x height`) down to `1x1`.
    pub mips: Vec<Vec<u8>>,
}

/// Pre-baked texture collection (`seed_tex`, `cumulus_3d`, and distant terrain/architecture LOD tiles).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BakedTextureSection {
    pub textures: Vec<BakedTextureImage>,
}

/// Index range for an instanced or static mesh LOD inside the shared vertex/index buffers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubmeshRange {
    pub mesh_id: u16,
    pub lod_level: u8,
    pub material_kind: MaterialKind,
    pub first_index: u32,
    pub index_count: u32,
    pub vertex_offset: u32,
    pub vertex_count: u32,
    pub local_bounding_radius: f32,
    pub label: String,
}

/// Named camera bookmark (e.g. each of the 16 countries in `world-slices-xxl` or 10 eras in `time-slices-xl`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneAnchorBookmark {
    pub index: u16,
    pub name: String,
    pub ring_layer: u8,
    pub tour_t_secs: f32,
    pub focus_pos: [f32; 3],
}

/// High-level scene manifest embedded in Section 1 (`MetadataJson`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeSceneMetadata {
    pub slug: String,
    pub app_id: String,
    pub title: String,
    pub subtitle: String,
    pub controls_hint: String,
    pub tour_duration_secs: f32,
    pub tour_loops: bool,
    pub has_great_turn: bool,
    pub default_fov_deg: f32,
    pub sun_direction: [f32; 3],
    pub sun_color_rgb: [f32; 3],
    pub sky_zenith_rgb: [f32; 3],
    pub sky_horizon_rgb: [f32; 3],
    pub water_level_y: f32,
    pub fog_density: f32,
    pub submeshes: Vec<SubmeshRange>,
    pub bookmarks: Vec<SceneAnchorBookmark>,
}

/// Encodes a unit 3D normal into 32-bit `snorm16x2` octahedral coordinates.
pub fn encode_oct_normal(n: [f32; 3]) -> [i16; 2] {
    let l1 = n[0].abs() + n[1].abs() + n[2].abs();
    if !l1.is_finite() || l1 < 1e-9 {
        return [0, i16::MAX];
    }
    let mut ox = n[0] / l1;
    let mut oy = n[1] / l1;
    if n[2] < 0.0 {
        let nx = (1.0 - oy.abs()) * if ox >= 0.0 { 1.0 } else { -1.0 };
        let ny = (1.0 - ox.abs()) * if oy >= 0.0 { 1.0 } else { -1.0 };
        ox = nx;
        oy = ny;
    }
    [
        (ox.clamp(-1.0, 1.0) * 32767.0).round() as i16,
        (oy.clamp(-1.0, 1.0) * 32767.0).round() as i16,
    ]
}

/// Decodes `snorm16x2` octahedral coordinates back into a normalized 3D vector.
pub fn decode_oct_normal(oct: [i16; 2]) -> [f32; 3] {
    let ox = (f32::from(oct[0]) / 32767.0).clamp(-1.0, 1.0);
    let oy = (f32::from(oct[1]) / 32767.0).clamp(-1.0, 1.0);
    let mut nz = 1.0 - ox.abs() - oy.abs();
    let (mut nx, mut ny) = (ox, oy);
    if nz < 0.0 {
        let t = (-nz).max(0.0);
        nx += if nx >= 0.0 { -t } else { t };
        ny += if ny >= 0.0 { -t } else { t };
    } else {
        nz = nz.max(0.0);
    }
    let len = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-9);
    [nx / len, ny / len, nz / len]
}

#[inline]
pub fn encode_uv_unorm16(uv: [f32; 2]) -> [u16; 2] {
    [
        (uv[0].rem_euclid(1.0) * 65535.0).round() as u16,
        (uv[1].rem_euclid(1.0) * 65535.0).round() as u16,
    ]
}

#[inline]
pub fn decode_uv_unorm16(uv: [u16; 2]) -> [f32; 2] {
    [f32::from(uv[0]) / 65535.0, f32::from(uv[1]) / 65535.0]
}

/// IEEE-754 `f32 -> f16` bit conversion for half-float UV / attribute packing.
pub fn f32_to_f16_bits(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;
    if exp == 255 {
        return sign | 0x7c00 | if mant != 0 { 0x0200 } else { 0 };
    }
    let new_exp = exp - 127 + 15;
    if new_exp >= 31 {
        return sign | 0x7c00;
    }
    if new_exp <= 0 {
        if new_exp < -10 {
            return sign;
        }
        let m = (mant | 0x0080_0000) >> (1 - new_exp + 13);
        return sign | (m as u16);
    }
    sign | ((new_exp as u16) << 10) | ((mant >> 13) as u16)
}

/// IEEE-754 `f16 -> f32` bit conversion.
pub fn f16_bits_to_f32(half: u16) -> f32 {
    let sign = u32::from(half & 0x8000) << 16;
    let exp = u32::from((half >> 10) & 0x1f);
    let mant = u32::from(half & 0x03ff);
    let bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e = -14i32;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            sign | (((e + 127) as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        sign | 0x7f80_0000 | (mant << 13)
    } else {
        sign | ((exp + 127 - 15) << 23) | (mant << 13)
    };
    f32::from_bits(bits)
}

#[inline]
fn unorm8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}
