//! Camera tour Catmull-Rom spline evaluation, shortest-arc quaternion slerp, and
//! right-handed Y-up / Metal `[0, 1]` clip-space projection math.

use super::codec::OwnedFWorld;
use super::format::FWorldCameraKey;

/// Evaluated camera pose at timestamp `t_secs`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraPose {
    pub pos: [f32; 3],
    /// Unit world-space camera quaternion `[x, y, z, w]` (RH Y-up, `-Z` forward, `+Y` up).
    pub quat: [f32; 4],
    pub fov_deg: f32,
    pub phase: f32,
}

impl Default for CameraPose {
    fn default() -> Self {
        Self::from_look_at([0.0, 20.0, 60.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 55.0, 0.0)
    }
}

impl CameraPose {
    /// Constructs a right-handed camera pose looking from `pos` toward `target`.
    pub fn from_look_at(
        pos: [f32; 3],
        target: [f32; 3],
        world_up: [f32; 3],
        fov_deg: f32,
        phase: f32,
    ) -> Self {
        let dir = sub3(target, pos);
        let fwd = normalize3_or(dir, [0.0, 0.0, -1.0]);
        let back = [-fwd[0], -fwd[1], -fwd[2]];
        let up_hint = normalize3_or(world_up, [0.0, 1.0, 0.0]);
        let mut right = cross3(up_hint, back);
        if length_sq3(right) < 1e-10 {
            right = cross3([0.0, 0.0, 1.0], back);
            if length_sq3(right) < 1e-10 {
                right = [1.0, 0.0, 0.0];
            }
        }
        let right = normalize3_or(right, [1.0, 0.0, 0.0]);
        let up = normalize3_or(cross3(back, right), [0.0, 1.0, 0.0]);
        let quat = quat_from_basis(right, up, back);
        Self {
            pos,
            quat,
            fov_deg: sanitize_fov(fov_deg),
            phase,
        }
    }

    /// World-space forward unit vector (local `-Z` rotated by `quat`).
    #[inline]
    pub fn forward(&self) -> [f32; 3] {
        normalize3_or(quat_rotate_vec3(self.quat, [0.0, 0.0, -1.0]), [0.0, 0.0, -1.0])
    }

    /// World-space right unit vector (local `+X` rotated by `quat`).
    #[inline]
    pub fn right(&self) -> [f32; 3] {
        normalize3_or(quat_rotate_vec3(self.quat, [1.0, 0.0, 0.0]), [1.0, 0.0, 0.0])
    }

    /// World-space up unit vector (local `+Y` rotated by `quat`).
    #[inline]
    pub fn up(&self) -> [f32; 3] {
        normalize3_or(quat_rotate_vec3(self.quat, [0.0, 1.0, 0.0]), [0.0, 1.0, 0.0])
    }

    /// Right-handed column-major 4x4 world-to-camera view matrix.
    pub fn view_matrix_col_major(&self) -> [f32; 16] {
        let r = self.right();
        let u = self.up();
        let f = self.forward();
        let b = [-f[0], -f[1], -f[2]];
        [
            r[0],
            u[0],
            b[0],
            0.0,
            r[1],
            u[1],
            b[1],
            0.0,
            r[2],
            u[2],
            b[2],
            0.0,
            -dot3(r, self.pos),
            -dot3(u, self.pos),
            -dot3(b, self.pos),
            1.0,
        ]
    }

    /// Right-handed column-major 4x4 perspective projection into Metal NDC (`z in [0, 1]`).
    pub fn proj_matrix_metal_col_major(&self, aspect: f32, near: f32, far: f32) -> [f32; 16] {
        let safe_aspect = if aspect.is_finite() && aspect > 1e-4 {
            aspect
        } else {
            16.0 / 9.0
        };
        let safe_near = if near.is_finite() && near > 1e-4 {
            near
        } else {
            0.1
        };
        let safe_far = if far.is_finite() && far > safe_near + 1e-3 {
            far
        } else {
            safe_near + 10_000.0
        };
        let fov_rad = sanitize_fov(self.fov_deg).to_radians();
        let f = 1.0 / (fov_rad * 0.5).tan();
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

    /// Combined column-major `proj * view` matrix for Metal rendering and frustum culling.
    #[inline]
    pub fn view_proj_metal_col_major(&self, aspect: f32, near: f32, far: f32) -> [f32; 16] {
        mat4_mul_col_major(
            &self.proj_matrix_metal_col_major(aspect, near, far),
            &self.view_matrix_col_major(),
        )
    }
}

impl OwnedFWorld {
    /// Samples the looping tour camera pose at `t_secs` using smooth centripetal Catmull-Rom
    /// position interpolation and shortest-arc quaternion slerp.
    pub fn sample_camera_pose(&self, t_secs: f32) -> CameraPose {
        sample_camera_pose(self.camera_keys(), self.header().tour_duration_secs, t_secs)
    }
}

/// Evaluates a looping camera keyframe track at `t_secs` using centripetal Catmull-Rom
/// position splines and shortest-arc quaternion slerp.
pub fn sample_camera_pose(
    keys: &[FWorldCameraKey],
    tour_duration_secs: f32,
    t_secs: f32,
) -> CameraPose {
    if keys.is_empty() {
        return CameraPose::default();
    }
    if keys.len() == 1 {
        let k = &keys[0];
        return CameraPose {
            pos: k.pos,
            quat: quat_normalize(k.quat),
            fov_deg: sanitize_fov(k.fov_deg),
            phase: k.phase,
        };
    }

    let n = keys.len();
    let last_t = keys[n - 1].t_secs;
    let duration = if tour_duration_secs.is_finite() && tour_duration_secs > 1e-4 {
        tour_duration_secs
    } else if last_t.is_finite() && last_t > 1e-4 {
        last_t
    } else {
        1.0
    };

    let t_clean = if t_secs.is_finite() { t_secs } else { 0.0 };
    let t = t_clean.rem_euclid(duration);

    let (i1, i2, alpha) = if t < keys[0].t_secs {
        // Wrap segment across loop boundary from keys[n-1] -> keys[0].
        let span = (duration - last_t).max(0.0) + keys[0].t_secs.max(0.0);
        let u = if span > 1e-5 {
            ((duration - last_t).max(0.0) + t) / span
        } else {
            0.0
        };
        (n - 1, 0, u.clamp(0.0, 1.0))
    } else if t >= last_t {
        // Wrap segment after final keyframe back to keys[0].
        let gap = (duration - last_t).max(0.0) + keys[0].t_secs.max(0.0);
        if gap > 1e-5 {
            let u = (t - last_t) / gap;
            (n - 1, 0, u.clamp(0.0, 1.0))
        } else {
            (n - 2, n - 1, 1.0)
        }
    } else {
        let upper = keys.partition_point(|k| k.t_secs <= t).clamp(1, n - 1);
        let lo = upper - 1;
        let dt = keys[upper].t_secs - keys[lo].t_secs;
        let u = if dt > 1e-6 {
            ((t - keys[lo].t_secs) / dt).clamp(0.0, 1.0)
        } else {
            0.0
        };
        (lo, upper, u)
    };

    let k1 = &keys[i1];
    let k2 = &keys[i2];
    let i0 = (i1 + n - 1) % n;
    let i3 = (i2 + 1) % n;

    let pos = if n >= 4 && !is_hard_camera_cut(k1, k2) {
        catmull_rom_centripetal3(keys[i0].pos, k1.pos, k2.pos, keys[i3].pos, alpha)
    } else {
        lerp3(k1.pos, k2.pos, alpha)
    };
    let quat = quat_slerp(k1.quat, k2.quat, alpha);
    let fov_deg = sanitize_fov(lerp(k1.fov_deg, k2.fov_deg, alpha));
    let phase = lerp(k1.phase, k2.phase, alpha);

    CameraPose {
        pos,
        quat,
        fov_deg,
        phase,
    }
}

/// Detects intentional hard jump cuts between consecutive camera keyframes to avoid spline overshoot.
#[inline]
fn is_hard_camera_cut(k1: &FWorldCameraKey, k2: &FWorldCameraKey) -> bool {
    let dt = (k2.t_secs - k1.t_secs).abs();
    dt < 1e-3 && length_sq3(sub3(k2.pos, k1.pos)) > 1.0
}

/// Centripetal Catmull-Rom interpolation (`alpha = 0.5`), guaranteed cusp-free and smooth.
fn catmull_rom_centripetal3(
    p0: [f32; 3],
    p1: [f32; 3],
    p2: [f32; 3],
    p3: [f32; 3],
    u: f32,
) -> [f32; 3] {
    let d01 = dist3(p0, p1).sqrt();
    let d12 = dist3(p1, p2).sqrt();
    let d23 = dist3(p2, p3).sqrt();
    if d12 < 1e-5 {
        return lerp3(p1, p2, u);
    }
    let t0 = 0.0f32;
    let t1 = t0 + d01.max(1e-4);
    let t2 = t1 + d12;
    let t3 = t2 + d23.max(1e-4);
    let t = t1 + u.clamp(0.0, 1.0) * (t2 - t1);

    let a1 = blend3(p0, p1, (t1 - t) / (t1 - t0), (t - t0) / (t1 - t0));
    let a2 = blend3(p1, p2, (t2 - t) / (t2 - t1), (t - t1) / (t2 - t1));
    let a3 = blend3(p2, p3, (t3 - t) / (t3 - t2), (t - t2) / (t3 - t2));

    let b1 = blend3(a1, a2, (t2 - t) / (t2 - t0), (t - t0) / (t2 - t0));
    let b2 = blend3(a2, a3, (t3 - t) / (t3 - t1), (t - t1) / (t3 - t1));

    blend3(b1, b2, (t2 - t) / (t2 - t1), (t - t1) / (t2 - t1))
}

#[inline]
fn sanitize_fov(fov_deg: f32) -> f32 {
    if fov_deg.is_finite() && fov_deg > 1.0 {
        fov_deg.clamp(15.0, 120.0)
    } else {
        55.0
    }
}

/// Normalizes quaternion `[x, y, z, w]`, falling back to identity `[0, 0, 0, 1]` if degenerate.
#[inline]
pub fn quat_normalize(q: [f32; 4]) -> [f32; 4] {
    let len_sq = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if len_sq > 1e-12 && len_sq.is_finite() {
        let inv = 1.0 / len_sq.sqrt();
        [q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// Shortest-arc spherical linear interpolation (slerp) between quaternions `a` and `b`.
pub fn quat_slerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let qa = quat_normalize(a);
    let mut qb = quat_normalize(b);
    let u = t.clamp(0.0, 1.0);
    let mut dot = qa[0] * qb[0] + qa[1] * qb[1] + qa[2] * qb[2] + qa[3] * qb[3];
    if dot < 0.0 {
        dot = -dot;
        qb = [-qb[0], -qb[1], -qb[2], -qb[3]];
    }
    if dot > 0.9995 {
        return quat_normalize([
            qa[0] + (qb[0] - qa[0]) * u,
            qa[1] + (qb[1] - qa[1]) * u,
            qa[2] + (qb[2] - qa[2]) * u,
            qa[3] + (qb[3] - qa[3]) * u,
        ]);
    }
    let theta_0 = dot.clamp(-1.0, 1.0).acos();
    let sin_theta_0 = theta_0.sin();
    if sin_theta_0.abs() < 1e-6 {
        return qa;
    }
    let theta = theta_0 * u;
    let s1 = theta.sin() / sin_theta_0;
    let s0 = theta.cos() - dot * s1;
    quat_normalize([
        s0 * qa[0] + s1 * qb[0],
        s0 * qa[1] + s1 * qb[1],
        s0 * qa[2] + s1 * qb[2],
        s0 * qa[3] + s1 * qb[3],
    ])
}

/// Rotates 3D vector `v` by unit quaternion `q = [x, y, z, w]`.
#[inline]
pub fn quat_rotate_vec3(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let qn = quat_normalize(q);
    let qv = [qn[0], qn[1], qn[2]];
    let w = qn[3];
    let t = mul3_scalar(cross3(qv, v), 2.0);
    let c = cross3(qv, t);
    [
        v[0] + w * t[0] + c[0],
        v[1] + w * t[1] + c[1],
        v[2] + w * t[2] + c[2],
    ]
}

/// Converts orthonormal right-handed basis columns `(right, up, back)` into unit quaternion `[x,y,z,w]`.
fn quat_from_basis(right: [f32; 3], up: [f32; 3], back: [f32; 3]) -> [f32; 4] {
    let r00 = right[0];
    let r10 = right[1];
    let r20 = right[2];
    let r01 = up[0];
    let r11 = up[1];
    let r21 = up[2];
    let r02 = back[0];
    let r12 = back[1];
    let r22 = back[2];

    let trace = r00 + r11 + r22;
    let q = if trace > 0.0 {
        let s = 2.0 * (trace + 1.0).sqrt();
        [(r21 - r12) / s, (r02 - r20) / s, (r10 - r01) / s, 0.25 * s]
    } else if r00 > r11 && r00 > r22 {
        let s = 2.0 * (1.0 + r00 - r11 - r22).max(1e-8).sqrt();
        [0.25 * s, (r01 + r10) / s, (r02 + r20) / s, (r21 - r12) / s]
    } else if r11 > r22 {
        let s = 2.0 * (1.0 + r11 - r00 - r22).max(1e-8).sqrt();
        [(r01 + r10) / s, 0.25 * s, (r12 + r21) / s, (r02 - r20) / s]
    } else {
        let s = 2.0 * (1.0 + r22 - r00 - r11).max(1e-8).sqrt();
        [(r02 + r20) / s, (r12 + r21) / s, 0.25 * s, (r10 - r01) / s]
    };
    quat_normalize(q)
}

/// Column-major 4x4 identity matrix.
#[inline]
pub const fn mat4_identity() -> [f32; 16] {
    [
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
    ]
}

/// Multiplies two column-major 4x4 matrices (`out = a * b`).
#[inline]
pub fn mat4_mul_col_major(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        let b0 = b[col * 4];
        let b1 = b[col * 4 + 1];
        let b2 = b[col * 4 + 2];
        let b3 = b[col * 4 + 3];
        for row in 0..4 {
            out[col * 4 + row] =
                a[row] * b0 + a[4 + row] * b1 + a[8 + row] * b2 + a[12 + row] * b3;
        }
    }
    out
}

/// Builds a column-major 4x4 matrix from translation, unit quaternion `[x,y,z,w]`, and scale (`T * R * S`).
#[inline]
pub fn mat4_from_trs_col_major(pos: [f32; 3], quat: [f32; 4], scale: [f32; 3]) -> [f32; 16] {
    let q = quat_normalize(quat);
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let xx = x * x;
    let yy = y * y;
    let zz = z * z;
    let xy = x * y;
    let xz = x * z;
    let yz = y * z;
    let wx = w * x;
    let wy = w * y;
    let wz = w * z;

    let sx = scale[0];
    let sy = scale[1];
    let sz = scale[2];

    [
        (1.0 - 2.0 * (yy + zz)) * sx,
        2.0 * (xy + wz) * sx,
        2.0 * (xz - wy) * sx,
        0.0,
        2.0 * (xy - wz) * sy,
        (1.0 - 2.0 * (xx + zz)) * sy,
        2.0 * (yz + wx) * sy,
        0.0,
        2.0 * (xz + wy) * sz,
        2.0 * (yz - wx) * sz,
        (1.0 - 2.0 * (xx + yy)) * sz,
        0.0,
        pos[0],
        pos[1],
        pos[2],
        1.0,
    ]
}

/// Converts a row-major 3x4 affine matrix (`FWorldInstance64.local_mat_3x4`) to column-major 4x4.
#[inline]
pub const fn mat4_from_row_major_3x4(m: &[f32; 12]) -> [f32; 16] {
    [
        m[0], m[4], m[8], 0.0,
        m[1], m[5], m[9], 0.0,
        m[2], m[6], m[10], 0.0,
        m[3], m[7], m[11], 1.0,
    ]
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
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
fn blend3(a: [f32; 3], b: [f32; 3], wa: f32, wb: f32) -> [f32; 3] {
    [
        a[0] * wa + b[0] * wb,
        a[1] * wa + b[1] * wb,
        a[2] * wa + b[2] * wb,
    ]
}

#[inline]
fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn mul3_scalar(v: [f32; 3], s: f32) -> [f32; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

#[inline]
fn length_sq3(v: [f32; 3]) -> f32 {
    dot3(v, v)
}

#[inline]
fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    length_sq3(sub3(a, b)).sqrt()
}

#[inline]
fn normalize3_or(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let lsq = length_sq3(v);
    if lsq > 1e-12 && lsq.is_finite() {
        let inv = 1.0 / lsq.sqrt();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        fallback
    }
}
