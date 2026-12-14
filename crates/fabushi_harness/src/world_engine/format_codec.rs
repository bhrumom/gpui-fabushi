//! Compact binary record types and quantization codecs for `.fbworld` v1.
//!
//! Includes:
//! - [`MeshletChunk`] (48 bytes/cluster: bounding sphere + backface cone)
//! - [`GaussianSplatChunk`] (32 bytes/splat: f32x3 pos, f16x3 scale, smallest-3 u32 quat,
//!   u8 opacity, SH0 RGB + SH1 directional harmonics)
//! - [`RadianceCell`] (32 bytes/probe: voxel coord, f16x3 radiance, spatial hash)
//! - Pure-Rust IEEE-754 binary16 and smallest-3 unit quaternion codecs.

/// Serialized byte size of one [`MeshletChunk`].
pub const MESHLET_CHUNK_BYTES: usize = 48;
/// Serialized byte size of one [`GaussianSplatChunk`] (16x smaller than float32 SH3).
pub const GAUSSIAN_SPLAT_BYTES: usize = 32;
/// Serialized byte size of one [`RadianceCell`].
pub const RADIANCE_CELL_BYTES: usize = 32;

/// 64-triangle cluster descriptor with bounding sphere and backface culling cone (48 bytes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshletChunk {
    pub center: [f32; 3],
    pub radius: f32,
    pub cone_apex: [f32; 3],
    pub cone_axis: [i8; 3],
    pub cone_cutoff: i8,
    pub vertex_offset: u32,
    pub vertex_count: u16,
    pub triangle_count: u16,
    pub material_id: u32,
    pub lod_level: u16,
    pub flags: u16,
}

impl MeshletChunk {
    /// Constructs a meshlet chunk from normalized cone axis and scalar cutoff in `[-1, 1]`.
    #[allow(clippy::too_many_arguments)]
    pub fn from_unit_cone(
        center: [f32; 3],
        radius: f32,
        cone_apex: [f32; 3],
        cone_axis: [f32; 3],
        cone_cutoff: f32,
        vertex_offset: u32,
        vertex_count: u16,
        triangle_count: u16,
        material_id: u32,
        lod_level: u16,
    ) -> Self {
        Self {
            center,
            radius: radius.max(0.0),
            cone_apex,
            cone_axis: [
                encode_snorm8(cone_axis[0]),
                encode_snorm8(cone_axis[1]),
                encode_snorm8(cone_axis[2]),
            ],
            cone_cutoff: encode_snorm8(cone_cutoff),
            vertex_offset,
            vertex_count,
            triangle_count,
            material_id,
            lod_level,
            flags: 0,
        }
    }

    #[inline]
    pub fn decode_cone_axis(&self) -> [f32; 3] {
        [
            decode_snorm8(self.cone_axis[0]),
            decode_snorm8(self.cone_axis[1]),
            decode_snorm8(self.cone_axis[2]),
        ]
    }

    #[inline]
    pub fn decode_cone_cutoff(&self) -> f32 {
        decode_snorm8(self.cone_cutoff)
    }

    pub fn write_le(&self, out: &mut Vec<u8>) {
        for v in self.center {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&self.radius.to_le_bytes());
        for v in self.cone_apex {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.push(self.cone_axis[0] as u8);
        out.push(self.cone_axis[1] as u8);
        out.push(self.cone_axis[2] as u8);
        out.push(self.cone_cutoff as u8);
        out.extend_from_slice(&self.vertex_offset.to_le_bytes());
        out.extend_from_slice(&self.vertex_count.to_le_bytes());
        out.extend_from_slice(&self.triangle_count.to_le_bytes());
        out.extend_from_slice(&self.material_id.to_le_bytes());
        out.extend_from_slice(&self.lod_level.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
    }

    pub fn read_le(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < MESHLET_CHUNK_BYTES {
            return None;
        }
        Some(Self {
            center: [
                read_f32_le(bytes, 0)?,
                read_f32_le(bytes, 4)?,
                read_f32_le(bytes, 8)?,
            ],
            radius: read_f32_le(bytes, 12)?,
            cone_apex: [
                read_f32_le(bytes, 16)?,
                read_f32_le(bytes, 20)?,
                read_f32_le(bytes, 24)?,
            ],
            cone_axis: [bytes[28] as i8, bytes[29] as i8, bytes[30] as i8],
            cone_cutoff: bytes[31] as i8,
            vertex_offset: read_u32_le(bytes, 32)?,
            vertex_count: read_u16_le(bytes, 36)?,
            triangle_count: read_u16_le(bytes, 38)?,
            material_id: read_u32_le(bytes, 40)?,
            lod_level: read_u16_le(bytes, 44)?,
            flags: read_u16_le(bytes, 46)?,
        })
    }
}

/// Compact quantized 3D Gaussian Splat record (exact 32 bytes/splat).
///
/// Packing:
/// - `position`: `f32 x 3` (12 bytes)
/// - `scale_f16`: IEEE-754 binary16 `u16 x 3` (6 bytes)
/// - `quat_packed`: smallest-3 quantized unit quaternion `u32` (4 bytes)
/// - `opacity`: unorm8 `u8` (1 byte)
/// - `sh0_rgb`: base DC radiance `u8 x 3` (3 bytes)
/// - `sh1_dir`: directional SH1 RGB gradients `i8 x 6` (6 bytes)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GaussianSplatChunk {
    pub position: [f32; 3],
    pub scale_f16: [u16; 3],
    pub quat_packed: u32,
    pub opacity: u8,
    pub sh0_rgb: [u8; 3],
    pub sh1_dir: [i8; 6],
}

impl GaussianSplatChunk {
    /// Quantizes continuous float parameters into a 32-byte compact splat.
    pub fn from_floats(
        position: [f32; 3],
        scale: [f32; 3],
        rotation_quat: [f32; 4],
        opacity: f32,
        sh0_rgb: [f32; 3],
        sh1_dir: [f32; 6],
    ) -> Self {
        Self {
            position,
            scale_f16: [
                f32_to_f16(scale[0].max(1e-4)),
                f32_to_f16(scale[1].max(1e-4)),
                f32_to_f16(scale[2].max(1e-4)),
            ],
            quat_packed: pack_quat_smallest3(rotation_quat),
            opacity: (opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
            sh0_rgb: [
                (sh0_rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                (sh0_rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                (sh0_rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
            ],
            sh1_dir: [
                encode_snorm8(sh1_dir[0]),
                encode_snorm8(sh1_dir[1]),
                encode_snorm8(sh1_dir[2]),
                encode_snorm8(sh1_dir[3]),
                encode_snorm8(sh1_dir[4]),
                encode_snorm8(sh1_dir[5]),
            ],
        }
    }

    #[inline]
    pub fn decode_scale(&self) -> [f32; 3] {
        [
            f16_to_f32(self.scale_f16[0]),
            f16_to_f32(self.scale_f16[1]),
            f16_to_f32(self.scale_f16[2]),
        ]
    }

    #[inline]
    pub fn decode_rotation(&self) -> [f32; 4] {
        unpack_quat_smallest3(self.quat_packed)
    }

    #[inline]
    pub fn decode_opacity(&self) -> f32 {
        f32::from(self.opacity) / 255.0
    }

    #[inline]
    pub fn decode_sh0_rgb(&self) -> [f32; 3] {
        [
            f32::from(self.sh0_rgb[0]) / 255.0,
            f32::from(self.sh0_rgb[1]) / 255.0,
            f32::from(self.sh0_rgb[2]) / 255.0,
        ]
    }

    pub fn write_le(&self, out: &mut Vec<u8>) {
        for v in self.position {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for s in self.scale_f16 {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out.extend_from_slice(&self.quat_packed.to_le_bytes());
        out.push(self.opacity);
        out.extend_from_slice(&self.sh0_rgb);
        for c in self.sh1_dir {
            out.push(c as u8);
        }
    }

    pub fn read_le(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < GAUSSIAN_SPLAT_BYTES {
            return None;
        }
        Some(Self {
            position: [
                read_f32_le(bytes, 0)?,
                read_f32_le(bytes, 4)?,
                read_f32_le(bytes, 8)?,
            ],
            scale_f16: [
                read_u16_le(bytes, 12)?,
                read_u16_le(bytes, 14)?,
                read_u16_le(bytes, 16)?,
            ],
            quat_packed: read_u32_le(bytes, 18)?,
            opacity: bytes[22],
            sh0_rgb: [bytes[23], bytes[24], bytes[25]],
            sh1_dir: [
                bytes[26] as i8,
                bytes[27] as i8,
                bytes[28] as i8,
                bytes[29] as i8,
                bytes[30] as i8,
                bytes[31] as i8,
            ],
        })
    }
}

/// World-space 3D spatial hash grid radiance probe entry (32 bytes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RadianceCell {
    pub cell_coord: [i32; 3],
    pub radiance_f16: [u16; 3],
    pub sample_count: u16,
    pub dominant_dir: [i8; 3],
    pub confidence: u8,
    pub spatial_hash: u64,
}

impl RadianceCell {
    pub fn from_probe(
        cell_coord: [i32; 3],
        radiance_rgb: [f32; 3],
        sample_count: u16,
        dominant_dir: [f32; 3],
        confidence: f32,
    ) -> Self {
        Self {
            cell_coord,
            radiance_f16: [
                f32_to_f16(radiance_rgb[0].max(0.0)),
                f32_to_f16(radiance_rgb[1].max(0.0)),
                f32_to_f16(radiance_rgb[2].max(0.0)),
            ],
            sample_count,
            dominant_dir: [
                encode_snorm8(dominant_dir[0]),
                encode_snorm8(dominant_dir[1]),
                encode_snorm8(dominant_dir[2]),
            ],
            confidence: (confidence.clamp(0.0, 1.0) * 255.0).round() as u8,
            spatial_hash: hash_voxel_coord(cell_coord),
        }
    }

    #[inline]
    pub fn decode_radiance_rgb(&self) -> [f32; 3] {
        [
            f16_to_f32(self.radiance_f16[0]),
            f16_to_f32(self.radiance_f16[1]),
            f16_to_f32(self.radiance_f16[2]),
        ]
    }

    pub fn write_le(&self, out: &mut Vec<u8>) {
        for c in self.cell_coord {
            out.extend_from_slice(&c.to_le_bytes());
        }
        for r in self.radiance_f16 {
            out.extend_from_slice(&r.to_le_bytes());
        }
        out.extend_from_slice(&self.sample_count.to_le_bytes());
        out.push(self.dominant_dir[0] as u8);
        out.push(self.dominant_dir[1] as u8);
        out.push(self.dominant_dir[2] as u8);
        out.push(self.confidence);
        out.extend_from_slice(&self.spatial_hash.to_le_bytes());
    }

    pub fn read_le(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < RADIANCE_CELL_BYTES {
            return None;
        }
        Some(Self {
            cell_coord: [
                read_i32_le(bytes, 0)?,
                read_i32_le(bytes, 4)?,
                read_i32_le(bytes, 8)?,
            ],
            radiance_f16: [
                read_u16_le(bytes, 12)?,
                read_u16_le(bytes, 14)?,
                read_u16_le(bytes, 16)?,
            ],
            sample_count: read_u16_le(bytes, 18)?,
            dominant_dir: [bytes[20] as i8, bytes[21] as i8, bytes[22] as i8],
            confidence: bytes[23],
            spatial_hash: read_u64_le(bytes, 24)?,
        })
    }
}

/// Deterministic 64-bit spatial voxel hash (Wang/PCG avalanche mix).
#[inline]
pub fn hash_voxel_coord(coord: [i32; 3]) -> u64 {
    let mut h = (coord[0] as u32 as u64).wrapping_mul(73_856_093)
        ^ (coord[1] as u32 as u64).wrapping_mul(19_349_663)
        ^ (coord[2] as u32 as u64).wrapping_mul(83_492_791);
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

/// Encodes `f32` into IEEE-754 binary16 (`u16`), clamping NaN/Inf safely to finite range.
#[inline]
pub fn f32_to_f16(value: f32) -> u16 {
    if !value.is_finite() {
        return if value.is_sign_negative() { 0xfbff } else { 0x7bff };
    }
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;
    if exp == 0 {
        return sign;
    }
    let new_exp = exp - 127 + 15;
    if new_exp >= 31 {
        return sign | 0x7bff;
    }
    if new_exp <= 0 {
        if new_exp < -10 {
            return sign;
        }
        let shifted = (mant | 0x0080_0000) >> (14 - new_exp);
        return sign | (shifted as u16);
    }
    let rounded = (mant + 0x0000_1000) >> 13;
    if rounded == 0x0400 {
        let bumped = new_exp + 1;
        if bumped >= 31 {
            return sign | 0x7bff;
        }
        return sign | ((bumped as u16) << 10);
    }
    sign | ((new_exp as u16) << 10) | (rounded as u16)
}

/// Decodes IEEE-754 binary16 (`u16`) into `f32`.
#[inline]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = (u32::from(bits & 0x8000)) << 16;
    let exp = (bits >> 10) & 0x1f;
    let mant = u32::from(bits & 0x03ff);
    let out_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e: i32 = -14;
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
        sign | ((u32::from(exp) + 112) << 23) | (mant << 13)
    };
    f32::from_bits(out_bits)
}

/// Compresses a unit quaternion `[x, y, z, w]` into 32 bits using smallest-three encoding.
#[inline]
pub fn pack_quat_smallest3(q: [f32; 4]) -> u32 {
    let norm = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    let mut u = if norm > 1e-8 && norm.is_finite() {
        [q[0] / norm, q[1] / norm, q[2] / norm, q[3] / norm]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };
    let mut max_idx = 0usize;
    let mut max_abs = u[0].abs();
    for (idx, val) in u.iter().enumerate().skip(1) {
        if val.abs() > max_abs {
            max_abs = val.abs();
            max_idx = idx;
        }
    }
    if u[max_idx] < 0.0 {
        for v in &mut u {
            *v = -*v;
        }
    }
    let mut packed = (max_idx as u32) << 30;
    let mut shift = 20u32;
    let inv_range = std::f32::consts::SQRT_2 * 0.5;
    for (idx, val) in u.iter().enumerate() {
        if idx == max_idx {
            continue;
        }
        let unit = (val * inv_range + 0.5).clamp(0.0, 1.0);
        let q10 = (unit * 1023.0).round() as u32 & 0x3ff;
        packed |= q10 << shift;
        shift = shift.saturating_sub(10);
    }
    packed
}

/// Decompresses a smallest-three 32-bit packed quaternion back to unit `[x, y, z, w]`.
#[inline]
pub fn unpack_quat_smallest3(packed: u32) -> [f32; 4] {
    let max_idx = ((packed >> 30) & 0x3) as usize;
    let c0 = ((packed >> 20) & 0x3ff) as f32 / 1023.0;
    let c1 = ((packed >> 10) & 0x3ff) as f32 / 1023.0;
    let c2 = (packed & 0x3ff) as f32 / 1023.0;
    let comps = [
        (c0 * 2.0 - 1.0) * std::f32::consts::FRAC_1_SQRT_2,
        (c1 * 2.0 - 1.0) * std::f32::consts::FRAC_1_SQRT_2,
        (c2 * 2.0 - 1.0) * std::f32::consts::FRAC_1_SQRT_2,
    ];
    let sum_sq = comps[0] * comps[0] + comps[1] * comps[1] + comps[2] * comps[2];
    let largest = (1.0 - sum_sq).max(0.0).sqrt();
    let mut out = [0.0f32; 4];
    let mut src = 0usize;
    for (idx, dst) in out.iter_mut().enumerate() {
        if idx == max_idx {
            *dst = largest;
        } else {
            *dst = comps[src];
            src += 1;
        }
    }
    let norm = (out[0] * out[0] + out[1] * out[1] + out[2] * out[2] + out[3] * out[3]).sqrt();
    if norm > 1e-8 {
        [out[0] / norm, out[1] / norm, out[2] / norm, out[3] / norm]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

#[inline]
fn encode_snorm8(v: f32) -> i8 {
    (v.clamp(-1.0, 1.0) * 127.0).round() as i8
}

#[inline]
fn decode_snorm8(v: i8) -> f32 {
    (f32::from(v) / 127.0).clamp(-1.0, 1.0)
}

#[inline]
pub(crate) fn read_u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let arr: [u8; 2] = bytes.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(arr))
}

#[inline]
pub(crate) fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let arr: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(arr))
}

#[inline]
pub(crate) fn read_i32_le(bytes: &[u8], off: usize) -> Option<i32> {
    let arr: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
    Some(i32::from_le_bytes(arr))
}

#[inline]
pub(crate) fn read_u64_le(bytes: &[u8], off: usize) -> Option<u64> {
    let arr: [u8; 8] = bytes.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(arr))
}

#[inline]
pub(crate) fn read_f32_le(bytes: &[u8], off: usize) -> Option<f32> {
    let arr: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
    Some(f32::from_le_bytes(arr))
}
