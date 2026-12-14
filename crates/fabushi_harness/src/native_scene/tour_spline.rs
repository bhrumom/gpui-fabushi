//! Smooth Hermite/Catmull-Rom + shortest-arc quaternion slerp camera tour spline
//! and Metal `[0, 1]` clip-space camera matrix helpers.

use serde::{Deserialize, Serialize};

/// Canonical 40-byte camera tour keyframe stored in `.fbscene` `CameraTour` sections.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CameraTourKeyframe {
    pub t_secs: f32,
    pub pos: [f32; 3],
    /// Unit quaternion `[x, y, z, w]` (camera-to-world orientation where `-Z` is forward, `+Y` is up).
    pub quat: [f32; 4],
    pub fov_deg: f32,
    pub turn_phase: f32,
}

impl CameraTourKeyframe {
    pub const BYTE_LEN: usize = 40;

    /// Builds a keyframe looking from `eye` toward `target` with `world_up` (`-Z` forward, `+Y` up).
    pub fn look_at(
        t_secs: f32,
        eye: [f32; 3],
        target: [f32; 3],
        world_up: [f32; 3],
        fov_deg: f32,
        turn_phase: f32,
    ) -> Self {
        Self {
            t_secs,
            pos: eye,
            quat: look_at_rh_quat(eye, target, world_up),
            fov_deg,
            turn_phase,
        }
    }

    pub fn to_le_bytes(self) -> [u8; Self::BYTE_LEN] {
        let mut out = [0u8; Self::BYTE_LEN];
        out[0..4].copy_from_slice(&self.t_secs.to_le_bytes());
        out[4..8].copy_from_slice(&self.pos[0].to_le_bytes());
        out[8..12].copy_from_slice(&self.pos[1].to_le_bytes());
        out[12..16].copy_from_slice(&self.pos[2].to_le_bytes());
        out[16..20].copy_from_slice(&self.quat[0].to_le_bytes());
        out[20..24].copy_from_slice(&self.quat[1].to_le_bytes());
        out[24..28].copy_from_slice(&self.quat[2].to_le_bytes());
        out[28..32].copy_from_slice(&self.quat[3].to_le_bytes());
        out[32..36].copy_from_slice(&self.fov_deg.to_le_bytes());
        out[36..40].copy_from_slice(&self.turn_phase.to_le_bytes());
        out
    }

    pub fn from_le_bytes(b: &[u8; Self::BYTE_LEN]) -> Self {
        let f = |off: usize| -> f32 {
            f32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
        };
        Self {
            t_secs: f(0),
            pos: [f(4), f(8), f(12)],
            quat: normalize_quat([f(16), f(20), f(24), f(28)]),
            fov_deg: f(32),
            turn_phase: f(36),
        }
    }
}

/// Instantaneous evaluated camera pose at timestamp `t_secs`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CameraPose {
    pub t_secs: f32,
    pub pos: [f32; 3],
    /// Normalized unit quaternion `[x, y, z, w]`.
    pub quat: [f32; 4],
    pub fov_deg: f32,
    pub turn_phase: f32,
}

/// Measured pose discontinuity between two [`CameraPose`] samples (e.g. across video-to-3D handoff).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PoseDelta {
    pub pos_l2: f32,
    pub quat_angle_rad: f32,
    pub fov_diff_deg: f32,
    pub turn_phase_diff: f32,
}

impl PoseDelta {
    pub fn is_exact_zero(&self) -> bool {
        self.pos_l2 == 0.0
            && self.quat_angle_rad == 0.0
            && self.fov_diff_deg == 0.0
            && self.turn_phase_diff == 0.0
    }
}

impl Default for CameraPose {
    fn default() -> Self {
        Self {
            t_secs: 0.0,
            pos: [0.0, 2.0, 8.0],
            quat: [0.0, 0.0, 0.0, 1.0],
            fov_deg: 55.0,
            turn_phase: 0.0,
        }
    }
}

impl CameraPose {
    /// Camera right axis (`+X` rotated by `quat`).
    pub fn right(&self) -> [f32; 3] {
        rotate_vec_by_quat(self.quat, [1.0, 0.0, 0.0])
    }

    /// Camera up axis (`+Y` rotated by `quat`).
    pub fn up(&self) -> [f32; 3] {
        rotate_vec_by_quat(self.quat, [0.0, 1.0, 0.0])
    }

    /// Camera forward direction (`-Z` rotated by `quat`, matching Three.js / Metal right-handed convention).
    pub fn forward(&self) -> [f32; 3] {
        rotate_vec_by_quat(self.quat, [0.0, 0.0, -1.0])
    }

    /// Computes exact Euclidean position, geodesic quaternion angle, FOV, and turn-phase delta.
    pub fn pose_delta(&self, other: &Self) -> PoseDelta {
        let dx = self.pos[0] - other.pos[0];
        let dy = self.pos[1] - other.pos[1];
        let dz = self.pos[2] - other.pos[2];
        let pos_l2 = (dx * dx + dy * dy + dz * dz).sqrt();
        let dot = quat_dot(self.quat, other.quat).abs().clamp(0.0, 1.0);
        let quat_angle_rad = if dot >= 1.0 { 0.0 } else { 2.0 * dot.acos() };
        PoseDelta {
            pos_l2,
            quat_angle_rad,
            fov_diff_deg: (self.fov_deg - other.fov_deg).abs(),
            turn_phase_diff: (self.turn_phase - other.turn_phase).abs(),
        }
    }

    /// Column-major 4x4 right-handed View matrix (`world -> camera`, ready for Metal `float4x4`).
    pub fn view_matrix_col_major(&self) -> [f32; 16] {
        let r = self.right();
        let u = self.up();
        let b = rotate_vec_by_quat(self.quat, [0.0, 0.0, 1.0]); // camera +Z (backward)
        let tx = -vec3_dot(r, self.pos);
        let ty = -vec3_dot(u, self.pos);
        let tz = -vec3_dot(b, self.pos);
        [
            r[0], u[0], b[0], 0.0, // col 0
            r[1], u[1], b[1], 0.0, // col 1
            r[2], u[2], b[2], 0.0, // col 2
            tx, ty, tz, 1.0, // col 3
        ]
    }

    /// Column-major 4x4 perspective Projection matrix using Metal `[0, 1]` NDC depth range.
    pub fn proj_matrix_metal_col_major(&self, aspect: f32, near: f32, far: f32) -> [f32; 16] {
        let safe_aspect = aspect.max(1e-3);
        let safe_near = near.max(1e-3);
        let safe_far = far.max(safe_near + 1.0);
        let fov_rad = self.fov_deg.clamp(10.0, 140.0).to_radians();
        let f = 1.0 / (0.5 * fov_rad).tan();
        let nf = 1.0 / (safe_near - safe_far);
        [
            f / safe_aspect,
            0.0,
            0.0,
            0.0,
            0.0,
            f,
            0.0,
            0.0,
            0.0,
            0.0,
            safe_far * nf,
            -1.0,
            0.0,
            0.0,
            safe_far * safe_near * nf,
            0.0,
        ]
    }

    /// Combined column-major 4x4 `Proj * View` matrix for Metal shaders & Gribb-Hartmann frustum planes.
    pub fn view_proj_metal_col_major(&self, aspect: f32, near: f32, far: f32) -> [f32; 16] {
        let p = self.proj_matrix_metal_col_major(aspect, near, far);
        let v = self.view_matrix_col_major();
        mul_mat4_col_major(&p, &v)
    }
}

/// Continuous `C^1` Catmull-Rom Hermite + shortest-arc quaternion slerp tour evaluator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraTourSpline {
    keyframes: Vec<CameraTourKeyframe>,
    duration_secs: f32,
    loops: bool,
}

impl CameraTourSpline {
    pub fn new(mut keyframes: Vec<CameraTourKeyframe>, duration_secs: f32, loops: bool) -> Self {
        keyframes.sort_by(|a, b| a.t_secs.total_cmp(&b.t_secs));
        for kf in &mut keyframes {
            kf.quat = normalize_quat(kf.quat);
        }
        let inferred_end = keyframes.last().map_or(1.0, |k| k.t_secs).max(0.001);
        let duration_secs = if duration_secs.is_finite() && duration_secs > 0.0 {
            duration_secs.max(inferred_end)
        } else {
            inferred_end
        };
        Self {
            keyframes,
            duration_secs,
            loops,
        }
    }

    pub fn keyframes(&self) -> &[CameraTourKeyframe] {
        &self.keyframes
    }

    pub fn duration_secs(&self) -> f32 {
        self.duration_secs
    }

    pub fn loops(&self) -> bool {
        self.loops
    }

    /// Evaluates the exact deterministic camera pose at `t_secs` in `O(log K)` time with zero allocations.
    pub fn sample_tour_pose(&self, t_secs: f32) -> CameraPose {
        let n = self.keyframes.len();
        if n == 0 {
            return CameraPose {
                t_secs: 0.0,
                ..CameraPose::default()
            };
        }
        let clean_t = if t_secs.is_finite() { t_secs } else { 0.0 };
        let t = if self.loops && self.duration_secs > 0.0 {
            clean_t.rem_euclid(self.duration_secs)
        } else {
            clean_t.clamp(0.0, self.duration_secs)
        };
        if n == 1 {
            let k = self.keyframes[0];
            return CameraPose {
                t_secs: t,
                pos: k.pos,
                quat: k.quat,
                fov_deg: k.fov_deg,
                turn_phase: k.turn_phase,
            };
        }

        let first_t = self.keyframes[0].t_secs;
        let last_t = self.keyframes[n - 1].t_secs;

        // Handle non-looping clamp outside [first_t, last_t] or looping wrap segment [last_t, duration + first_t].
        if !self.loops {
            if t <= first_t {
                let k = self.keyframes[0];
                return CameraPose {
                    t_secs: t,
                    pos: k.pos,
                    quat: k.quat,
                    fov_deg: k.fov_deg,
                    turn_phase: k.turn_phase,
                };
            }
            if t >= last_t {
                let k = self.keyframes[n - 1];
                return CameraPose {
                    t_secs: t,
                    pos: k.pos,
                    quat: k.quat,
                    fov_deg: k.fov_deg,
                    turn_phase: k.turn_phase,
                };
            }
        } else if t < first_t || t >= last_t {
            let wrap_span = (self.duration_secs - last_t + first_t).max(1e-5);
            let elapsed = if t >= last_t {
                t - last_t
            } else {
                (self.duration_secs - last_t) + t
            };
            let u = (elapsed / wrap_span).clamp(0.0, 1.0);
            let k0 = self.keyframes[(n + n - 2) % n];
            let k1 = self.keyframes[n - 1];
            let k2 = self.keyframes[0];
            let k3 = self.keyframes[1 % n];
            return interpolate_segment(t, u, &k0, &k1, &k2, &k3);
        }

        let upper = self.keyframes.partition_point(|k| k.t_secs <= t);
        let i1 = upper.saturating_sub(1).min(n - 2);
        let i2 = i1 + 1;
        let i0 = if i1 > 0 {
            i1 - 1
        } else if self.loops {
            n - 1
        } else {
            0
        };
        let i3 = if i2 + 1 < n {
            i2 + 1
        } else if self.loops {
            0
        } else {
            n - 1
        };

        let k1 = self.keyframes[i1];
        let k2 = self.keyframes[i2];
        let dt = (k2.t_secs - k1.t_secs).max(1e-6);
        let u = ((t - k1.t_secs) / dt).clamp(0.0, 1.0);
        interpolate_segment(
            t,
            u,
            &self.keyframes[i0],
            &k1,
            &k2,
            &self.keyframes[i3],
        )
    }
}

fn interpolate_segment(
    t_secs: f32,
    u: f32,
    k0: &CameraTourKeyframe,
    k1: &CameraTourKeyframe,
    k2: &CameraTourKeyframe,
    k3: &CameraTourKeyframe,
) -> CameraPose {
    if u <= 0.0 {
        return CameraPose {
            t_secs,
            pos: k1.pos,
            quat: k1.quat,
            fov_deg: k1.fov_deg,
            turn_phase: k1.turn_phase,
        };
    }
    if u >= 1.0 {
        return CameraPose {
            t_secs,
            pos: k2.pos,
            quat: k2.quat,
            fov_deg: k2.fov_deg,
            turn_phase: k2.turn_phase,
        };
    }
    let pos = [
        catmull_rom_scalar(k0.pos[0], k1.pos[0], k2.pos[0], k3.pos[0], u),
        catmull_rom_scalar(k0.pos[1], k1.pos[1], k2.pos[1], k3.pos[1], u),
        catmull_rom_scalar(k0.pos[2], k1.pos[2], k2.pos[2], k3.pos[2], u),
    ];
    let quat = quat_slerp_shortest(k1.quat, k2.quat, u);
    let smooth_u = u * u * (3.0 - 2.0 * u);
    let fov_deg = k1.fov_deg + (k2.fov_deg - k1.fov_deg) * smooth_u;
    let turn_phase = k1.turn_phase + (k2.turn_phase - k1.turn_phase) * smooth_u;
    CameraPose {
        t_secs,
        pos,
        quat,
        fov_deg,
        turn_phase,
    }
}

#[inline]
fn catmull_rom_scalar(p0: f32, p1: f32, p2: f32, p3: f32, u: f32) -> f32 {
    let u2 = u * u;
    let u3 = u2 * u;
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * u
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * u2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * u3)
}

#[inline]
pub fn quat_dot(a: [f32; 4], b: [f32; 4]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

#[inline]
pub fn normalize_quat(q: [f32; 4]) -> [f32; 4] {
    let len2 = quat_dot(q, q);
    if !len2.is_finite() || len2 < 1e-12 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let inv = 1.0 / len2.sqrt();
    [q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv]
}

/// Shortest-arc normalized quaternion spherical linear interpolation.
pub fn quat_slerp_shortest(a: [f32; 4], mut b: [f32; 4], t: f32) -> [f32; 4] {
    let mut cos_half = quat_dot(a, b);
    if cos_half < 0.0 {
        b = [-b[0], -b[1], -b[2], -b[3]];
        cos_half = -cos_half;
    }
    if cos_half > 0.9995 {
        return normalize_quat([
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
            a[3] + (b[3] - a[3]) * t,
        ]);
    }
    let half_theta = cos_half.clamp(-1.0, 1.0).acos();
    let sin_half = half_theta.sin();
    if sin_half.abs() < 1e-6 {
        return normalize_quat(a);
    }
    let wa = ((1.0 - t) * half_theta).sin() / sin_half;
    let wb = (t * half_theta).sin() / sin_half;
    normalize_quat([
        a[0] * wa + b[0] * wb,
        a[1] * wa + b[1] * wb,
        a[2] * wa + b[2] * wb,
        a[3] * wa + b[3] * wb,
    ])
}

/// Computes a right-handed camera-to-world unit quaternion `[x, y, z, w]` looking from `eye` at `target`.
pub fn look_at_rh_quat(eye: [f32; 3], target: [f32; 3], world_up: [f32; 3]) -> [f32; 4] {
    let mut z_axis = [
        eye[0] - target[0],
        eye[1] - target[1],
        eye[2] - target[2],
    ];
    let z_len = vec3_len(z_axis);
    if z_len < 1e-6 {
        z_axis = [0.0, 0.0, 1.0];
    } else {
        z_axis = [z_axis[0] / z_len, z_axis[1] / z_len, z_axis[2] / z_len];
    }

    let mut x_axis = vec3_cross(world_up, z_axis);
    let mut x_len = vec3_len(x_axis);
    if x_len < 1e-6 {
        let fallback_up = if z_axis[1].abs() < 0.9 {
            [0.0, 1.0, 0.0]
        } else {
            [1.0, 0.0, 0.0]
        };
        x_axis = vec3_cross(fallback_up, z_axis);
        x_len = vec3_len(x_axis).max(1e-6);
    }
    x_axis = [x_axis[0] / x_len, x_axis[1] / x_len, x_axis[2] / x_len];
    let y_axis = vec3_cross(z_axis, x_axis);

    // Rotation matrix columns: col0 = x_axis, col1 = y_axis, col2 = z_axis.
    let m00 = x_axis[0];
    let m10 = x_axis[1];
    let m20 = x_axis[2];
    let m01 = y_axis[0];
    let m11 = y_axis[1];
    let m21 = y_axis[2];
    let m02 = z_axis[0];
    let m12 = z_axis[1];
    let m22 = z_axis[2];

    let trace = m00 + m11 + m22;
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [(m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s]
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        [0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s]
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        [(m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s]
    } else {
        let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        [(m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s]
    };
    normalize_quat(q)
}

#[inline]
fn rotate_vec_by_quat(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let u = [q[0], q[1], q[2]];
    let s = q[3];
    let uv = vec3_cross(u, v);
    let uuv = vec3_cross(u, uv);
    [
        v[0] + 2.0 * (s * uv[0] + uuv[0]),
        v[1] + 2.0 * (s * uv[1] + uuv[1]),
        v[2] + 2.0 * (s * uv[2] + uuv[2]),
    ]
}

#[inline]
fn vec3_dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn vec3_len(v: [f32; 3]) -> f32 {
    vec3_dot(v, v).sqrt()
}

#[inline]
fn vec3_cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn mul_mat4_col_major(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0f32;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}
