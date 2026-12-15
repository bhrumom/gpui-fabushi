//! Locked `FBWLD002` `#[repr(C)]` POD structures, Cigolle octahedral normal codec,
//! and sRGB-to-linear helpers matching `macos_fworld_engine.m` and `compile_fworld.mjs` bit-for-bit.

use super::format::{
    FWorldMaterialId, read_f32_le, read_i16_le, read_u16_le, read_u32_le, write_f32_le,
    write_i16_le, write_u16_le, write_u32_le,
};

/// 48-byte mesh descriptor (`SECTION_MESHES`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FWorldMeshDesc {
    pub first_index: u32,
    pub index_count: u32,
    pub vertex_offset: u32,
    pub vertex_count: u32,
    pub bounds_center: [f32; 3],
    pub bounds_radius: f32,
    pub material_id: u16,
    pub flags: u16,
    pub lod_max_dist: f32,
    pub pad: [u32; 2],
}

impl FWorldMeshDesc {
    pub const BYTE_SIZE: usize = 48;

    #[inline]
    pub fn from_le_bytes(buf: &[u8]) -> Self {
        Self {
            first_index: read_u32_le(buf, 0),
            index_count: read_u32_le(buf, 4),
            vertex_offset: read_u32_le(buf, 8),
            vertex_count: read_u32_le(buf, 12),
            bounds_center: [
                read_f32_le(buf, 16),
                read_f32_le(buf, 20),
                read_f32_le(buf, 24),
            ],
            bounds_radius: read_f32_le(buf, 28),
            material_id: read_u16_le(buf, 32),
            flags: read_u16_le(buf, 34),
            lod_max_dist: read_f32_le(buf, 36),
            pad: [read_u32_le(buf, 40), read_u32_le(buf, 44)],
        }
    }

    #[inline]
    pub fn write_le_bytes(&self, out: &mut [u8]) {
        write_u32_le(out, 0, self.first_index);
        write_u32_le(out, 4, self.index_count);
        write_u32_le(out, 8, self.vertex_offset);
        write_u32_le(out, 12, self.vertex_count);
        write_f32_le(out, 16, self.bounds_center[0]);
        write_f32_le(out, 20, self.bounds_center[1]);
        write_f32_le(out, 24, self.bounds_center[2]);
        write_f32_le(out, 28, self.bounds_radius);
        write_u16_le(out, 32, self.material_id);
        write_u16_le(out, 34, self.flags);
        write_f32_le(out, 36, self.lod_max_dist);
        write_u32_le(out, 40, self.pad[0]);
        write_u32_le(out, 44, self.pad[1]);
    }
}

/// Encodes a 3D unit normal into Cigolle octahedral snorm16 (`-32767..=32767`).
#[inline]
pub fn encode_oct_normal(n: [f32; 3]) -> [i16; 2] {
    let l1 = n[0].abs() + n[1].abs() + n[2].abs();
    let (mut ox, mut oy) = if l1 > 1e-8 && l1.is_finite() {
        (n[0] / l1, n[1] / l1)
    } else {
        (0.0, 0.0)
    };
    if n[2] < 0.0 {
        let sx = if ox >= 0.0 { 1.0 } else { -1.0 };
        let sy = if oy >= 0.0 { 1.0 } else { -1.0 };
        let prev_x = ox;
        ox = (1.0 - oy.abs()) * sx;
        oy = (1.0 - prev_x.abs()) * sy;
    }
    let qx = (ox.clamp(-1.0, 1.0) * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
    let qy = (oy.clamp(-1.0, 1.0) * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
    [qx, qy]
}

/// Decodes Cigolle octahedral snorm16 (`-32767..=32767`) back into a unit 3D normal.
#[inline]
pub fn decode_oct_normal(oct: [i16; 2]) -> [f32; 3] {
    let mut x = (f32::from(oct[0]) / 32767.0).clamp(-1.0, 1.0);
    let mut y = (f32::from(oct[1]) / 32767.0).clamp(-1.0, 1.0);
    let z = 1.0 - x.abs() - y.abs();
    if z < 0.0 {
        let sx = if x >= 0.0 { 1.0 } else { -1.0 };
        let sy = if y >= 0.0 { 1.0 } else { -1.0 };
        let prev_x = x;
        x = (1.0 - y.abs()) * sx;
        y = (1.0 - prev_x.abs()) * sy;
    }
    let len = (x * x + y * y + z * z).sqrt();
    if len > 1e-8 {
        [x / len, y / len, z / len]
    } else {
        [0.0, 1.0, 0.0]
    }
}

/// Converts an sRGB `u8` color channel (`0..=255`) into linear `f32` (`0.0..=1.0`).
#[inline]
pub fn srgb_u8_to_linear(c: u8) -> f32 {
    let s = f32::from(c) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// 24-byte packed vertex (`SECTION_VERTICES`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FWorldVertex24 {
    pub pos: [f32; 3],
    pub oct_normal: [i16; 2],
    pub uv_unorm16: [u16; 2],
    pub color_rgba8: [u8; 4],
}

impl FWorldVertex24 {
    pub const BYTE_SIZE: usize = 24;

    #[inline]
    pub fn from_unpacked(
        pos: [f32; 3],
        normal: [f32; 3],
        uv: [f32; 2],
        color_rgba8: [u8; 4],
    ) -> Self {
        let u = (uv[0].clamp(0.0, 1.0) * 65535.0).round() as u16;
        let v = (uv[1].clamp(0.0, 1.0) * 65535.0).round() as u16;
        Self {
            pos,
            oct_normal: encode_oct_normal(normal),
            uv_unorm16: [u, v],
            color_rgba8,
        }
    }

    #[inline]
    pub fn normal(&self) -> [f32; 3] {
        decode_oct_normal(self.oct_normal)
    }

    #[inline]
    pub fn uv(&self) -> [f32; 2] {
        [
            f32::from(self.uv_unorm16[0]) / 65535.0,
            f32::from(self.uv_unorm16[1]) / 65535.0,
        ]
    }

    #[inline]
    pub fn color_linear_rgba(&self) -> [f32; 4] {
        [
            srgb_u8_to_linear(self.color_rgba8[0]),
            srgb_u8_to_linear(self.color_rgba8[1]),
            srgb_u8_to_linear(self.color_rgba8[2]),
            f32::from(self.color_rgba8[3]) / 255.0,
        ]
    }

    #[inline]
    pub fn from_le_bytes(buf: &[u8]) -> Self {
        Self {
            pos: [
                read_f32_le(buf, 0),
                read_f32_le(buf, 4),
                read_f32_le(buf, 8),
            ],
            oct_normal: [read_i16_le(buf, 12), read_i16_le(buf, 14)],
            uv_unorm16: [read_u16_le(buf, 16), read_u16_le(buf, 18)],
            color_rgba8: [buf[20], buf[21], buf[22], buf[23]],
        }
    }

    #[inline]
    pub fn write_le_bytes(&self, out: &mut [u8]) {
        write_f32_le(out, 0, self.pos[0]);
        write_f32_le(out, 4, self.pos[1]);
        write_f32_le(out, 8, self.pos[2]);
        write_i16_le(out, 12, self.oct_normal[0]);
        write_i16_le(out, 14, self.oct_normal[1]);
        write_u16_le(out, 16, self.uv_unorm16[0]);
        write_u16_le(out, 18, self.uv_unorm16[1]);
        out[20..24].copy_from_slice(&self.color_rgba8);
    }
}

/// 64-byte instance record (`SECTION_INSTANCES`) with row-major 3x4 affine transform.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FWorldInstance64 {
    /// Row-major 3x4 `[r00, r01, r02, tx, r10, r11, r12, ty, r20, r21, r22, tz]`.
    pub local_mat_3x4: [f32; 12],
    /// World-scaled bounding sphere radius (`mesh.bounds_radius * max_axis_scale(local_mat_3x4)`).
    pub bounds_radius: f32,
    pub mesh_id: u32,
    pub node_id: u16,
    pub material_id: u16,
    pub color_rgba8: [u8; 4],
}

impl FWorldInstance64 {
    pub const BYTE_SIZE: usize = 64;

    #[inline]
    pub const fn identity(
        mesh_id: u32,
        node_id: u16,
        material_id: u16,
        bounds_radius: f32,
    ) -> Self {
        Self {
            local_mat_3x4: [
                1.0, 0.0, 0.0, 0.0,
                0.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 1.0, 0.0,
            ],
            bounds_radius,
            mesh_id,
            node_id,
            material_id,
            color_rgba8: [255, 255, 255, 255],
        }
    }

    #[inline]
    pub const fn translation(&self) -> [f32; 3] {
        [
            self.local_mat_3x4[3],
            self.local_mat_3x4[7],
            self.local_mat_3x4[11],
        ]
    }

    /// Converts the row-major 3x4 affine matrix into a column-major 4x4 matrix.
    #[inline]
    pub const fn to_mat4_col_major(&self) -> [f32; 16] {
        let m = &self.local_mat_3x4;
        [
            m[0], m[4], m[8], 0.0,
            m[1], m[5], m[9], 0.0,
            m[2], m[6], m[10], 0.0,
            m[3], m[7], m[11], 1.0,
        ]
    }

    /// Resolves authoritative material ID (`self.material_id`, falling back to `mesh_material_id`
    /// if `>= 24`).
    #[inline]
    pub const fn effective_material_id(&self, mesh_material_id: u16) -> FWorldMaterialId {
        match FWorldMaterialId::from_u16(self.material_id) {
            Some(m) => m,
            None => FWorldMaterialId::from_u16_lossy(mesh_material_id),
        }
    }

    #[inline]
    pub fn from_le_bytes(buf: &[u8]) -> Self {
        let mut local_mat_3x4 = [0.0f32; 12];
        for (i, slot) in local_mat_3x4.iter_mut().enumerate() {
            *slot = read_f32_le(buf, i * 4);
        }
        Self {
            local_mat_3x4,
            bounds_radius: read_f32_le(buf, 48),
            mesh_id: read_u32_le(buf, 52),
            node_id: read_u16_le(buf, 56),
            material_id: read_u16_le(buf, 58),
            color_rgba8: [buf[60], buf[61], buf[62], buf[63]],
        }
    }

    #[inline]
    pub fn write_le_bytes(&self, out: &mut [u8]) {
        for (i, &val) in self.local_mat_3x4.iter().enumerate() {
            write_f32_le(out, i * 4, val);
        }
        write_f32_le(out, 48, self.bounds_radius);
        write_u32_le(out, 52, self.mesh_id);
        write_u16_le(out, 56, self.node_id);
        write_u16_le(out, 58, self.material_id);
        out[60..64].copy_from_slice(&self.color_rgba8);
    }
}

/// 40-byte camera tour keyframe (`SECTION_CAMERA_KEYS`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FWorldCameraKey {
    pub t_secs: f32,
    pub pos: [f32; 3],
    /// Unit world-space camera quaternion `[x, y, z, w]` (RH Y-up, `-Z` forward).
    pub quat: [f32; 4],
    pub fov_deg: f32,
    pub phase: f32,
}

impl FWorldCameraKey {
    pub const BYTE_SIZE: usize = 40;

    #[inline]
    pub fn from_le_bytes(buf: &[u8]) -> Self {
        Self {
            t_secs: read_f32_le(buf, 0),
            pos: [
                read_f32_le(buf, 4),
                read_f32_le(buf, 8),
                read_f32_le(buf, 12),
            ],
            quat: [
                read_f32_le(buf, 16),
                read_f32_le(buf, 20),
                read_f32_le(buf, 24),
                read_f32_le(buf, 28),
            ],
            fov_deg: read_f32_le(buf, 32),
            phase: read_f32_le(buf, 36),
        }
    }

    #[inline]
    pub fn write_le_bytes(&self, out: &mut [u8]) {
        write_f32_le(out, 0, self.t_secs);
        write_f32_le(out, 4, self.pos[0]);
        write_f32_le(out, 8, self.pos[1]);
        write_f32_le(out, 12, self.pos[2]);
        write_f32_le(out, 16, self.quat[0]);
        write_f32_le(out, 20, self.quat[1]);
        write_f32_le(out, 24, self.quat[2]);
        write_f32_le(out, 28, self.quat[3]);
        write_f32_le(out, 32, self.fov_deg);
        write_f32_le(out, 36, self.phase);
    }
}

/// 16-byte dynamic node track header (`SECTION_NODE_TRACKS`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FWorldNodeTrackHeader {
    pub node_id: u32,
    /// 0-based index into the keyframe table immediately following all headers.
    pub key_offset: u32,
    pub key_count: u32,
    pub flags: u32,
}

impl FWorldNodeTrackHeader {
    pub const BYTE_SIZE: usize = 16;

    #[inline]
    pub fn from_le_bytes(buf: &[u8]) -> Self {
        Self {
            node_id: read_u32_le(buf, 0),
            key_offset: read_u32_le(buf, 4),
            key_count: read_u32_le(buf, 8),
            flags: read_u32_le(buf, 12),
        }
    }

    #[inline]
    pub fn write_le_bytes(&self, out: &mut [u8]) {
        write_u32_le(out, 0, self.node_id);
        write_u32_le(out, 4, self.key_offset);
        write_u32_le(out, 8, self.key_count);
        write_u32_le(out, 12, self.flags);
    }
}

/// 44-byte dynamic node TRS keyframe (`SECTION_NODE_TRACKS`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FWorldNodeKeyframe {
    pub t_secs: f32,
    pub pos: [f32; 3],
    pub quat: [f32; 4],
    pub scale: [f32; 3],
}

impl FWorldNodeKeyframe {
    pub const BYTE_SIZE: usize = 44;

    #[inline]
    pub fn from_le_bytes(buf: &[u8]) -> Self {
        Self {
            t_secs: read_f32_le(buf, 0),
            pos: [
                read_f32_le(buf, 4),
                read_f32_le(buf, 8),
                read_f32_le(buf, 12),
            ],
            quat: [
                read_f32_le(buf, 16),
                read_f32_le(buf, 20),
                read_f32_le(buf, 24),
                read_f32_le(buf, 28),
            ],
            scale: [
                read_f32_le(buf, 32),
                read_f32_le(buf, 36),
                read_f32_le(buf, 40),
            ],
        }
    }

    #[inline]
    pub fn write_le_bytes(&self, out: &mut [u8]) {
        write_f32_le(out, 0, self.t_secs);
        write_f32_le(out, 4, self.pos[0]);
        write_f32_le(out, 8, self.pos[1]);
        write_f32_le(out, 12, self.pos[2]);
        write_f32_le(out, 16, self.quat[0]);
        write_f32_le(out, 20, self.quat[1]);
        write_f32_le(out, 24, self.quat[2]);
        write_f32_le(out, 28, self.quat[3]);
        write_f32_le(out, 32, self.scale[0]);
        write_f32_le(out, 36, self.scale[1]);
        write_f32_le(out, 40, self.scale[2]);
    }
}

/// 32-byte point light descriptor (`SECTION_LIGHTS`). `color_rgb` is linear HDR `f32`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FWorldLight {
    pub pos: [f32; 3],
    pub radius: f32,
    pub color_rgb: [f32; 3],
    pub intensity: f32,
}

impl FWorldLight {
    pub const BYTE_SIZE: usize = 32;

    #[inline]
    pub const fn zero() -> Self {
        Self {
            pos: [0.0; 3],
            radius: 0.0,
            color_rgb: [0.0; 3],
            intensity: 0.0,
        }
    }

    #[inline]
    pub fn from_le_bytes(buf: &[u8]) -> Self {
        Self {
            pos: [
                read_f32_le(buf, 0),
                read_f32_le(buf, 4),
                read_f32_le(buf, 8),
            ],
            radius: read_f32_le(buf, 12),
            color_rgb: [
                read_f32_le(buf, 16),
                read_f32_le(buf, 20),
                read_f32_le(buf, 24),
            ],
            intensity: read_f32_le(buf, 28),
        }
    }

    #[inline]
    pub fn write_le_bytes(&self, out: &mut [u8]) {
        write_f32_le(out, 0, self.pos[0]);
        write_f32_le(out, 4, self.pos[1]);
        write_f32_le(out, 8, self.pos[2]);
        write_f32_le(out, 12, self.radius);
        write_f32_le(out, 16, self.color_rgb[0]);
        write_f32_le(out, 20, self.color_rgb[1]);
        write_f32_le(out, 24, self.color_rgb[2]);
        write_f32_le(out, 28, self.intensity);
    }
}

// Compile-time ABI layout guarantees matching `macos_fworld_engine.m` and `compile_fworld.mjs`.
const _: () = assert!(std::mem::size_of::<FWorldMeshDesc>() == 48);
const _: () = assert!(std::mem::size_of::<FWorldVertex24>() == 24);
const _: () = assert!(std::mem::size_of::<FWorldInstance64>() == 64);
const _: () = assert!(std::mem::size_of::<FWorldCameraKey>() == 40);
const _: () = assert!(std::mem::size_of::<FWorldNodeTrackHeader>() == 16);
const _: () = assert!(std::mem::size_of::<FWorldNodeKeyframe>() == 44);
const _: () = assert!(std::mem::size_of::<FWorldLight>() == 32);
