//! 3D camera, frustum/meshlet cone culling, spatial hash radiance cache, PID DRS controller,
//! and matrix algebra primitives for [`super::gpu_kernel`].

use super::format::{
    CameraKeyframe, MeshletChunk, RadianceCell, WorldHeader, f32_to_f16, hash_voxel_coord,
};

/// Screen-space tile edge dimension for 3DGS binning and rasterization.
pub const SPLAT_TILE_SIZE: usize = 16;
/// Early transmittance termination threshold (`T < 0.004`).
pub const EARLY_TRANSMITTANCE_CUTOFF: f32 = 0.004;

/// 6DoF camera state for native world rendering and Spacewarp reprojection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraPose {
    pub position: [f32; 3],
    pub target: [f32; 3],
    pub up: [f32; 3],
    pub fov_deg: f32,
    pub near: f32,
    pub far: f32,
}

impl CameraPose {
    pub fn from_keyframe(kf: CameraKeyframe) -> Self {
        Self {
            position: kf.position,
            target: kf.target,
            up: normalize3(kf.up),
            fov_deg: kf.fov_deg.clamp(20.0, 110.0),
            near: 0.1,
            far: 240.0,
        }
    }

    /// Right-handed look-at view matrix (column-major).
    pub fn view_matrix(&self) -> [f32; 16] {
        let f = normalize3(sub3(self.target, self.position));
        let s = normalize3(cross3(f, self.up));
        let u = cross3(s, f);
        let p = self.position;
        [
            s[0], u[0], -f[0], 0.0,
            s[1], u[1], -f[1], 0.0,
            s[2], u[2], -f[2], 0.0,
            -dot3(s, p), -dot3(u, p), dot3(f, p), 1.0,
        ]
    }

    /// Right-handed OpenGL/NDC `[-1, 1]` perspective projection matrix (column-major).
    pub fn proj_matrix(&self, aspect: f32) -> [f32; 16] {
        let aspect = aspect.max(0.1);
        let fov_rad = self.fov_deg.clamp(15.0, 120.0).to_radians();
        let f = 1.0 / (fov_rad * 0.5).tan();
        let nf = 1.0 / (self.near - self.far);
        [
            f / aspect, 0.0, 0.0, 0.0,
            0.0, f, 0.0, 0.0,
            0.0, 0.0, (self.far + self.near) * nf, -1.0,
            0.0, 0.0, 2.0 * self.far * self.near * nf, 0.0,
        ]
    }

    pub fn view_proj_matrix(&self, aspect: f32) -> [f32; 16] {
        mat4_mul(&self.proj_matrix(aspect), &self.view_matrix())
    }

    /// Orbits camera smoothly around `self.target`.
    pub fn orbit(&mut self, delta_yaw_rad: f32, delta_pitch_rad: f32) {
        let offset = sub3(self.position, self.target);
        let dist = len3(offset).max(0.5);
        let mut yaw = offset[2].atan2(offset[0]) + delta_yaw_rad;
        if !yaw.is_finite() {
            yaw = 0.0;
        }
        let horiz = (offset[0] * offset[0] + offset[2] * offset[2]).sqrt();
        let pitch = (offset[1].atan2(horiz) + delta_pitch_rad).clamp(-1.42, 1.42);
        let cp = pitch.cos();
        self.position = [
            self.target[0] + dist * cp * yaw.cos(),
            self.target[1] + dist * pitch.sin(),
            self.target[2] + dist * cp * yaw.sin(),
        ];
    }

    /// Pans camera + target together along screen-aligned right/up vectors.
    pub fn pan(&mut self, delta_right: f32, delta_up: f32) {
        let forward = normalize3(sub3(self.target, self.position));
        let right = normalize3(cross3(forward, self.up));
        let up = cross3(right, forward);
        let shift = add3(scale3(right, delta_right), scale3(up, delta_up));
        self.position = add3(self.position, shift);
        self.target = add3(self.target, shift);
    }

    /// Scales orbit radius around `self.target` safely within `[1.2, 120.0]`.
    pub fn zoom(&mut self, factor: f32) {
        let offset = sub3(self.position, self.target);
        let dist = (len3(offset) * factor.clamp(0.5, 2.0)).clamp(1.2, 120.0);
        let dir = normalize3(offset);
        self.position = add3(self.target, scale3(dir, dist));
    }
}

/// Six normalized frustum clip planes `(a, b, c, d)` where `a*x + b*y + c*z + d >= 0` is inside.
#[derive(Debug, Clone, Copy)]
pub struct FrustumPlanes {
    pub planes: [[f32; 4]; 6],
}

impl FrustumPlanes {
    /// Gribb-Hartmann frustum extraction from a column-major view-projection matrix.
    pub fn from_view_proj(m: &[f32; 16]) -> Self {
        let row = |r: usize| [m[r], m[4 + r], m[8 + r], m[12 + r]];
        let (r0, r1, r2, r3) = (row(0), row(1), row(2), row(3));
        let norm = |p: [f32; 4]| {
            let l = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt().max(1e-7);
            [p[0] / l, p[1] / l, p[2] / l, p[3] / l]
        };
        let add4 = |a: [f32; 4], b: [f32; 4]| [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]];
        let sub4 = |a: [f32; 4], b: [f32; 4]| [a[0] - b[0], a[1] - b[1], a[2] - b[2], a[3] - b[3]];
        Self {
            planes: [
                norm(add4(r3, r0)),
                norm(sub4(r3, r0)),
                norm(add4(r3, r1)),
                norm(sub4(r3, r1)),
                norm(add4(r3, r2)),
                norm(sub4(r3, r2)),
            ],
        }
    }
}

/// Output summary of GPU-driven frustum + backface cone meshlet culling.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MeshletCullResult {
    pub visible_indices: Vec<u32>,
    pub total_meshlets: usize,
    pub frustum_culled: usize,
    pub cone_culled: usize,
}

/// Performs tight SIMD-friendly sphere frustum culling and normal-cone backface culling.
pub fn cull_meshlets(
    meshlets: &[MeshletChunk],
    frustum: &FrustumPlanes,
    camera_pos: [f32; 3],
) -> MeshletCullResult {
    let mut result = MeshletCullResult {
        visible_indices: Vec::with_capacity(meshlets.len()),
        total_meshlets: meshlets.len(),
        frustum_culled: 0,
        cone_culled: 0,
    };

    for (idx, m) in meshlets.iter().enumerate() {
        let mut inside = true;
        for plane in &frustum.planes {
            let dist = plane[0] * m.center[0]
                + plane[1] * m.center[1]
                + plane[2] * m.center[2]
                + plane[3];
            if dist < -m.radius {
                inside = false;
                break;
            }
        }
        if !inside {
            result.frustum_culled += 1;
            continue;
        }

        let cutoff = m.decode_cone_cutoff();
        if cutoff < 0.99 {
            let view_dir = normalize3(sub3(m.cone_apex, camera_pos));
            let axis = m.decode_cone_axis();
            if dot3(view_dir, axis) >= cutoff {
                result.cone_culled += 1;
                continue;
            }
        }
        result.visible_indices.push(idx as u32);
    }
    result
}

/// O(1) world-space 3D spatial hash radiance probe grid with temporal EMA update.
#[derive(Debug, Clone)]
pub struct SpatialRadianceCache {
    cell_size: f32,
    mask: usize,
    slots: Vec<Option<RadianceCell>>,
    count: usize,
    fallback_ambient: [f32; 3],
}

impl SpatialRadianceCache {
    pub fn from_cells(
        cells: &[RadianceCell],
        cell_size: f32,
        fallback_ambient: [f32; 3],
    ) -> Self {
        let cap = (cells.len().saturating_mul(2).max(64)).next_power_of_two();
        let mut cache = Self {
            cell_size: cell_size.max(0.25),
            mask: cap - 1,
            slots: vec![None; cap],
            count: 0,
            fallback_ambient,
        };
        for &cell in cells {
            cache.insert_cell(cell);
        }
        cache
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    fn world_to_voxel(&self, world_pos: [f32; 3]) -> [i32; 3] {
        [
            (world_pos[0] / self.cell_size).floor() as i32,
            (world_pos[1] / self.cell_size).floor() as i32,
            (world_pos[2] / self.cell_size).floor() as i32,
        ]
    }

    fn insert_cell(&mut self, cell: RadianceCell) {
        let base = (cell.spatial_hash as usize) & self.mask;
        for probe in 0..16 {
            let idx = (base + probe) & self.mask;
            match self.slots[idx] {
                None => {
                    self.slots[idx] = Some(cell);
                    self.count += 1;
                    return;
                }
                Some(existing) if existing.cell_coord == cell.cell_coord => {
                    self.slots[idx] = Some(cell);
                    return;
                }
                _ => {}
            }
        }
        self.slots[base] = Some(cell);
    }

    /// O(1) indirect radiance lookup at `world_pos`.
    #[inline]
    pub fn query(&self, world_pos: [f32; 3]) -> [f32; 3] {
        let coord = self.world_to_voxel(world_pos);
        let hash = hash_voxel_coord(coord);
        let base = (hash as usize) & self.mask;
        for probe in 0..8 {
            let idx = (base + probe) & self.mask;
            match self.slots[idx] {
                Some(cell) if cell.cell_coord == coord => return cell.decode_radiance_rgb(),
                None => break,
                _ => {}
            }
        }
        self.fallback_ambient
    }

    /// Temporally blends `sample_rgb` into the voxel probe at `world_pos` using EMA `alpha`.
    pub fn update_ema(&mut self, world_pos: [f32; 3], sample_rgb: [f32; 3], alpha: f32) {
        let a = alpha.clamp(0.01, 1.0);
        let coord = self.world_to_voxel(world_pos);
        let hash = hash_voxel_coord(coord);
        let base = (hash as usize) & self.mask;
        for probe in 0..16 {
            let idx = (base + probe) & self.mask;
            match &mut self.slots[idx] {
                Some(cell) if cell.cell_coord == coord => {
                    let prev = cell.decode_radiance_rgb();
                    let next = [
                        prev[0] * (1.0 - a) + sample_rgb[0] * a,
                        prev[1] * (1.0 - a) + sample_rgb[1] * a,
                        prev[2] * (1.0 - a) + sample_rgb[2] * a,
                    ];
                    cell.radiance_f16 = [
                        f32_to_f16(next[0].max(0.0)),
                        f32_to_f16(next[1].max(0.0)),
                        f32_to_f16(next[2].max(0.0)),
                    ];
                    cell.sample_count = cell.sample_count.saturating_add(1);
                    return;
                }
                None => {
                    self.slots[idx] = Some(RadianceCell::from_probe(
                        coord,
                        sample_rgb,
                        1,
                        [0.0, 1.0, 0.0],
                        0.5,
                    ));
                    self.count += 1;
                    return;
                }
                _ => {}
            }
        }
    }
}

/// Closed-loop PID controller for Dynamic Resolution Scaling targeting 60Hz or 120Hz frame budgets.
#[derive(Debug, Clone)]
pub struct DrsPidController {
    target_ms: f32,
    min_scale: f32,
    max_scale: f32,
    current_scale: f32,
    integral: f32,
    prev_error: f32,
}

impl DrsPidController {
    pub fn new(target_fps: u16, min_scale: f32, max_scale: f32) -> Self {
        let fps = f32::from(target_fps.clamp(30, 240));
        let min_s = min_scale.clamp(0.35, 1.0);
        let max_s = max_scale.clamp(min_s, 1.25);
        Self {
            target_ms: 1000.0 / fps,
            min_scale: min_s,
            max_scale: max_s,
            current_scale: max_s.min(1.0),
            integral: 0.0,
            prev_error: 0.0,
        }
    }

    /// Updates internal resolution scale from measured frame time in milliseconds.
    pub fn update(&mut self, measured_frame_ms: f32) -> f32 {
        let ms = measured_frame_ms.clamp(0.1, 250.0);
        let error = (self.target_ms - ms) / self.target_ms;
        if error.abs() < 0.06 {
            self.prev_error = error;
            return self.current_scale;
        }
        self.integral = (self.integral + error * 0.25).clamp(-1.0, 1.0);
        let derivative = error - self.prev_error;
        self.prev_error = error;

        let step = (0.14 * error + 0.04 * self.integral + 0.03 * derivative).clamp(-0.12, 0.06);
        self.current_scale = (self.current_scale + step).clamp(self.min_scale, self.max_scale);
        self.current_scale
    }

    #[inline]
    pub fn current_scale(&self) -> f32 {
        self.current_scale
    }

    #[inline]
    pub fn target_frame_ms(&self) -> f32 {
        self.target_ms
    }
}

pub(crate) fn sample_camera_tour(keys: &[CameraKeyframe], t: f32, duration: f32) -> CameraPose {
    if keys.len() == 1 {
        return CameraPose::from_keyframe(keys[0]);
    }
    let n = keys.len();
    let mut seg = n - 1;
    for i in 0..n - 1 {
        if t >= keys[i].time_secs && t <= keys[i + 1].time_secs {
            seg = i;
            break;
        }
    }
    let k0 = keys[seg];
    let k1 = keys[(seg + 1) % n];
    let span = if seg + 1 < n {
        (k1.time_secs - k0.time_secs).max(0.01)
    } else {
        (duration - k0.time_secs).max(0.01)
    };
    let raw = ((t - k0.time_secs) / span).clamp(0.0, 1.0);
    let u = raw * raw * (3.0 - 2.0 * raw);
    CameraPose {
        position: lerp3(k0.position, k1.position, u),
        target: lerp3(k0.target, k1.target, u),
        up: normalize3(lerp3(k0.up, k1.up, u)),
        fov_deg: k0.fov_deg + (k1.fov_deg - k0.fov_deg) * u,
        near: 0.1,
        far: 240.0,
    }
}

#[inline]
pub(crate) fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub(crate) fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub(crate) fn scale3(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
pub(crate) fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
pub(crate) fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub(crate) fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub(crate) fn len3(v: [f32; 3]) -> f32 {
    dot3(v, v).sqrt()
}

#[inline]
pub(crate) fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let l = len3(v);
    if l > 1e-6 {
        [v[0] / l, v[1] / l, v[2] / l]
    } else {
        [0.0, 1.0, 0.0]
    }
}

#[inline]
pub(crate) fn transform_point_view(v: &[f32; 16], p: [f32; 3]) -> [f32; 3] {
    [
        v[0] * p[0] + v[4] * p[1] + v[8] * p[2] + v[12],
        v[1] * p[0] + v[5] * p[1] + v[9] * p[2] + v[13],
        v[2] * p[0] + v[6] * p[1] + v[10] * p[2] + v[14],
    ]
}

#[inline]
pub(crate) fn mat4_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            out[col * 4 + row] = a[row] * b[col * 4]
                + a[4 + row] * b[col * 4 + 1]
                + a[8 + row] * b[col * 4 + 2]
                + a[12 + row] * b[col * 4 + 3];
        }
    }
    out
}

#[inline]
pub(crate) fn mat4_mul_vec4(m: &[f32; 16], v: [f32; 4]) -> [f32; 4] {
    [
        m[0] * v[0] + m[4] * v[1] + m[8] * v[2] + m[12] * v[3],
        m[1] * v[0] + m[5] * v[1] + m[9] * v[2] + m[13] * v[3],
        m[2] * v[0] + m[6] * v[1] + m[10] * v[2] + m[14] * v[3],
        m[3] * v[0] + m[7] * v[1] + m[11] * v[2] + m[15] * v[3],
    ]
}

pub(crate) fn mat4_invert(m: &[f32; 16]) -> Option<[f32; 16]> {
    let mut inv = [0.0f32; 16];
    inv[0] = m[5] * m[10] * m[15] - m[5] * m[11] * m[14] - m[9] * m[6] * m[15]
        + m[9] * m[7] * m[14]
        + m[13] * m[6] * m[11]
        - m[13] * m[7] * m[10];
    inv[4] = -m[4] * m[10] * m[15] + m[4] * m[11] * m[14] + m[8] * m[6] * m[15]
        - m[8] * m[7] * m[14]
        - m[12] * m[6] * m[11]
        + m[12] * m[7] * m[10];
    inv[8] = m[4] * m[9] * m[15] - m[4] * m[11] * m[13] - m[8] * m[5] * m[15]
        + m[8] * m[7] * m[13]
        + m[12] * m[5] * m[11]
        - m[12] * m[7] * m[9];
    inv[12] = -m[4] * m[9] * m[14] + m[4] * m[10] * m[13] + m[8] * m[5] * m[14]
        - m[8] * m[6] * m[13]
        - m[12] * m[5] * m[10]
        + m[12] * m[6] * m[9];
    inv[1] = -m[1] * m[10] * m[15] + m[1] * m[11] * m[14] + m[9] * m[2] * m[15]
        - m[9] * m[3] * m[14]
        - m[13] * m[2] * m[11]
        + m[13] * m[3] * m[10];
    inv[5] = m[0] * m[10] * m[15] - m[0] * m[11] * m[14] - m[8] * m[2] * m[15]
        + m[8] * m[3] * m[14]
        + m[12] * m[2] * m[11]
        - m[12] * m[3] * m[10];
    inv[9] = -m[0] * m[9] * m[15] + m[0] * m[11] * m[13] + m[8] * m[1] * m[15]
        - m[8] * m[3] * m[13]
        - m[12] * m[1] * m[11]
        + m[12] * m[3] * m[9];
    inv[13] = m[0] * m[9] * m[14] - m[0] * m[10] * m[13] - m[8] * m[1] * m[14]
        + m[8] * m[2] * m[13]
        + m[12] * m[1] * m[10]
        - m[12] * m[2] * m[9];
    inv[2] = m[1] * m[6] * m[15] - m[1] * m[7] * m[14] - m[5] * m[2] * m[15]
        + m[5] * m[3] * m[14]
        + m[13] * m[2] * m[7]
        - m[13] * m[3] * m[6];
    inv[6] = -m[0] * m[6] * m[15] + m[0] * m[7] * m[14] + m[4] * m[2] * m[15]
        - m[4] * m[3] * m[14]
        - m[12] * m[2] * m[7]
        + m[12] * m[3] * m[6];
    inv[10] = m[0] * m[5] * m[15] - m[0] * m[7] * m[13] - m[4] * m[1] * m[15]
        + m[4] * m[3] * m[13]
        + m[12] * m[1] * m[7]
        - m[12] * m[3] * m[5];
    inv[14] = -m[0] * m[5] * m[14] + m[0] * m[6] * m[13] + m[4] * m[1] * m[14]
        - m[4] * m[2] * m[13]
        - m[12] * m[1] * m[6]
        + m[12] * m[2] * m[5];
    inv[3] = -m[1] * m[6] * m[11] + m[1] * m[7] * m[10] + m[5] * m[2] * m[11]
        - m[5] * m[3] * m[10]
        - m[9] * m[2] * m[7]
        + m[9] * m[3] * m[6];
    inv[7] = m[0] * m[6] * m[11] - m[0] * m[7] * m[10] - m[4] * m[2] * m[11]
        + m[4] * m[3] * m[10]
        + m[8] * m[2] * m[7]
        - m[8] * m[3] * m[6];
    inv[11] = -m[0] * m[5] * m[11] + m[0] * m[7] * m[9] + m[4] * m[1] * m[11]
        - m[4] * m[3] * m[9]
        - m[8] * m[1] * m[7]
        + m[8] * m[3] * m[5];
    inv[15] = m[0] * m[5] * m[10] - m[0] * m[6] * m[9] - m[4] * m[1] * m[10]
        + m[4] * m[2] * m[9]
        + m[8] * m[1] * m[6]
        - m[8] * m[2] * m[5];

    let det = m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12];
    if !det.is_finite() || det.abs() < 1e-8 {
        return None;
    }
    let inv_det = 1.0 / det;
    for v in &mut inv {
        *v *= inv_det;
    }
    Some(inv)
}

#[derive(Clone, Copy)]
pub(crate) struct ProjectedSplat {
    pub sx: f32,
    pub sy: f32,
    pub depth: f32,
    pub opacity: f32,
    pub conic: [f32; 3],
    pub rgb: [f32; 3],
    pub motion: [f32; 2],
    pub tile_min_x: usize,
    pub tile_max_x: usize,
    pub tile_min_y: usize,
    pub tile_max_y: usize,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn rasterize_splat_tiles(
    projected: &[ProjectedSplat],
    tile_bins: &[Vec<u32>],
    tiles_x: usize,
    tiles_y: usize,
    w_us: usize,
    h_us: usize,
    bgra: &mut [u8],
    depth: &mut [f32],
    motion_vectors: &mut [[f32; 2]],
) {
    for ty in 0..tiles_y {
        let py_start = ty * SPLAT_TILE_SIZE;
        let py_end = (py_start + SPLAT_TILE_SIZE).min(h_us);
        for tx in 0..tiles_x {
            let bin = &tile_bins[ty * tiles_x + tx];
            if bin.is_empty() {
                continue;
            }
            let px_start = tx * SPLAT_TILE_SIZE;
            let px_end = (px_start + SPLAT_TILE_SIZE).min(w_us);
            for py in py_start..py_end {
                let row_off = py * w_us;
                let fy = py as f32 + 0.5;
                for px in px_start..px_end {
                    let fx = px as f32 + 0.5;
                    let (mut ar, mut ag, mut ab) = (0.0f32, 0.0f32, 0.0f32);
                    let mut trans = 1.0f32;
                    let mut hit_z = f32::INFINITY;
                    let mut hit_mv = [0.0f32; 2];
                    for &sp_idx in bin {
                        let sp = &projected[sp_idx as usize];
                        let dx = fx - sp.sx;
                        let dy = fy - sp.sy;
                        let power = -0.5 * (sp.conic[0] * dx * dx + sp.conic[2] * dy * dy);
                        if power < -8.0 {
                            continue;
                        }
                        let alpha = (sp.opacity * power.exp()).min(0.99);
                        if alpha < (1.0 / 255.0) {
                            continue;
                        }
                        if !hit_z.is_finite() && alpha > 0.14 {
                            hit_z = sp.depth;
                            hit_mv = sp.motion;
                        }
                        let w_col = alpha * trans;
                        ar += sp.rgb[0] * w_col;
                        ag += sp.rgb[1] * w_col;
                        ab += sp.rgb[2] * w_col;
                        trans *= 1.0 - alpha;
                        if trans < EARLY_TRANSMITTANCE_CUTOFF {
                            break;
                        }
                    }
                    if trans < 0.999 {
                        let idx = row_off + px;
                        let p4 = idx * 4;
                        let bg_b = f32::from(bgra[p4]) / 255.0;
                        let bg_g = f32::from(bgra[p4 + 1]) / 255.0;
                        let bg_r = f32::from(bgra[p4 + 2]) / 255.0;
                        bgra[p4] = ((ab + bg_b * trans).clamp(0.0, 1.0) * 255.0) as u8;
                        bgra[p4 + 1] = ((ag + bg_g * trans).clamp(0.0, 1.0) * 255.0) as u8;
                        bgra[p4 + 2] = ((ar + bg_r * trans).clamp(0.0, 1.0) * 255.0) as u8;
                        bgra[p4 + 3] = 255;
                        depth[idx] = hit_z;
                        motion_vectors[idx] = hit_mv;
                    }
                }
            }
        }
    }
}

pub(crate) fn fill_atmospheric_backdrop(bgra: &mut [u8], w: usize, h: usize, header: &WorldHeader) {
    let base_r = f32::from(header.background_rgba[0]);
    let base_g = f32::from(header.background_rgba[1]);
    let base_b = f32::from(header.background_rgba[2]);
    let sun_r = header.sun_color[0] * 42.0;
    let sun_g = header.sun_color[1] * 38.0;
    let sun_b = header.sun_color[2] * 36.0;
    let inv_h = 1.0 / (h.max(1) as f32);
    for y in 0..h {
        let v = (y as f32) * inv_h;
        let horizon = (1.0 - (v - 0.58).abs() * 2.2).clamp(0.0, 1.0).powi(2);
        let zenith = (1.0 - v).clamp(0.0, 1.0);
        let r = (base_r * (0.65 + 0.55 * zenith) + sun_r * horizon).clamp(0.0, 255.0) as u8;
        let g = (base_g * (0.65 + 0.55 * zenith) + sun_g * horizon).clamp(0.0, 255.0) as u8;
        let b = (base_b * (0.72 + 0.58 * zenith) + sun_b * horizon).clamp(0.0, 255.0) as u8;
        let row = y * w * 4;
        for x in 0..w {
            let p = row + x * 4;
            bgra[p] = b;
            bgra[p + 1] = g;
            bgra[p + 2] = r;
            bgra[p + 3] = 255;
        }
    }
}
