//! Pure-Rust 3D SDF Sculpting & Normal-Sprite Baker for Fabushi Prism Avatars (zero GPUI dep).
//!
//! Raymarches each of the 16 original Fabushi 3D-SDF objects once per resolution into a compact
//! Structure-of-Arrays `PrismNormalSprite` containing only covered pixels (`u, v, nx, ny, nz, alpha`)
//! plus exact 3D-surface-normal projected eye coordinates (`cx, cy, w, h, tilt`).

use super::prism_catalog::PrismShapeId;

const DEG_TO_RAD: f32 = std::f32::consts::PI / 180.0;

#[inline]
fn clamp(v: f32, lo: f32, hi: f32) -> f32 {
    v.max(lo).min(hi)
}

#[inline]
fn smin2(a: f32, b: f32, k: f32) -> f32 {
    if k <= 0.0 {
        return a.min(b);
    }
    let h = (k - (a - b).abs()).max(0.0) / k;
    a.min(b) - h * h * k * 0.25
}

#[inline]
fn smax2(a: f32, b: f32, k: f32) -> f32 {
    if k <= 0.0 {
        return a.max(b);
    }
    let h = (k - (a - b).abs()).max(0.0) / k;
    a.max(b) + h * h * k * 0.25
}

#[inline]
fn sd_sphere(x: f32, y: f32, z: f32, c: [f32; 3], r: f32) -> f32 {
    let dx = x - c[0];
    let dy = y - c[1];
    let dz = z - c[2];
    (dx * dx + dy * dy + dz * dz).sqrt() - r
}

#[inline]
fn sd_ellipsoid(x: f32, y: f32, z: f32, c: [f32; 3], r: [f32; 3]) -> f32 {
    let dx = x - c[0];
    let dy = y - c[1];
    let dz = z - c[2];
    let k0 = ((dx / r[0]).powi(2) + (dy / r[1]).powi(2) + (dz / r[2]).powi(2)).sqrt();
    if k0 < 1e-6 {
        return -r[0].min(r[1]).min(r[2]);
    }
    let k1 = ((dx / (r[0] * r[0])).powi(2)
        + (dy / (r[1] * r[1])).powi(2)
        + (dz / (r[2] * r[2])).powi(2))
    .sqrt();
    k0 * (k0 - 1.0) / k1
}

#[inline]
fn sd_ellipsoid_rot_z(x: f32, y: f32, z: f32, c: [f32; 3], r: [f32; 3], deg_z: f32) -> f32 {
    let rad = -deg_z * DEG_TO_RAD;
    let (sn, cs) = rad.sin_cos();
    let dx = x - c[0];
    let dy = y - c[1];
    let px = dx * cs - dy * sn;
    let py = dx * sn + dy * cs;
    sd_ellipsoid(px, py, z - c[2], [0.0, 0.0, 0.0], r)
}

#[inline]
fn sd_capsule(x: f32, y: f32, z: f32, a: [f32; 3], b: [f32; 3], r: f32) -> f32 {
    let bax = b[0] - a[0];
    let bay = b[1] - a[1];
    let baz = b[2] - a[2];
    let baba = bax * bax + bay * bay + baz * baz;
    let pax = x - a[0];
    let pay = y - a[1];
    let paz = z - a[2];
    let h = clamp((pax * bax + pay * bay + paz * baz) / baba, 0.0, 1.0);
    let rx = pax - bax * h;
    let ry = pay - bay * h;
    let rz = paz - baz * h;
    (rx * rx + ry * ry + rz * rz).sqrt() - r
}

#[inline]
fn sd_round_cone(x: f32, y: f32, z: f32, a: [f32; 3], b: [f32; 3], r1: f32, r2: f32) -> f32 {
    let bax = b[0] - a[0];
    let bay = b[1] - a[1];
    let baz = b[2] - a[2];
    let l2 = bax * bax + bay * bay + baz * baz;
    let rr = r1 - r2;
    let a2 = l2 - rr * rr;
    let il2 = 1.0 / l2;
    let pax = x - a[0];
    let pay = y - a[1];
    let paz = z - a[2];
    let y0 = pax * bax + pay * bay + paz * baz;
    let z0 = y0 - l2;
    let tx = pax * l2 - bax * y0;
    let ty = pay * l2 - bay * y0;
    let tz = paz * l2 - baz * y0;
    let x2 = tx * tx + ty * ty + tz * tz;
    let y2 = y0 * y0 * l2;
    let z2 = z0 * z0 * l2;
    let k = sign_js(rr) * rr * rr * x2;
    if sign_js(z0) * a2 * z2 > k {
        return (x2 + z2).sqrt() * il2 - r2;
    }
    if sign_js(y0) * a2 * y2 < k {
        return (x2 + y2).sqrt() * il2 - r1;
    }
    ((x2 * a2 * il2).max(0.0).sqrt() + y0 * rr) * il2 - r1
}

#[inline]
fn sign_js(v: f32) -> f32 {
    if v > 0.0 {
        1.0
    } else if v < 0.0 {
        -1.0
    } else {
        0.0
    }
}

#[inline]
fn sd_round_box(x: f32, y: f32, z: f32, c: [f32; 3], b: [f32; 3], r: f32) -> f32 {
    let qx = (x - c[0]).abs() - (b[0] - r);
    let qy = (y - c[1]).abs() - (b[1] - r);
    let qz = (z - c[2]).abs() - (b[2] - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    let oz = qz.max(0.0);
    (ox * ox + oy * oy + oz * oz).sqrt() + qx.max(qy).max(qz).min(0.0) - r
}

#[inline]
fn sd_torus_xy(x: f32, y: f32, z: f32, c: [f32; 3], big_r: f32, r: f32) -> f32 {
    let dx = x - c[0];
    let dy = y - c[1];
    let dz = z - c[2];
    let q = (dx * dx + dy * dy).sqrt() - big_r;
    (q * q + dz * dz).sqrt() - r
}

#[inline]
fn sd_torus_xz(x: f32, y: f32, z: f32, c: [f32; 3], big_r: f32, r: f32) -> f32 {
    let dx = x - c[0];
    let dy = y - c[1];
    let dz = z - c[2];
    let q = (dx * dx + dz * dz).sqrt() - big_r;
    (q * q + dy * dy).sqrt() - r
}

#[inline]
fn extrude_2d(d2: f32, z: f32, hd: f32, bev: f32) -> f32 {
    let w = z.abs() - hd;
    d2.max(w).min(0.0) + d2.max(0.0).hypot(w.max(0.0)) - bev
}

#[inline]
fn sd_tri_2d(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, cx: f32, cy: f32) -> f32 {
    let e0x = bx - ax;
    let e0y = by - ay;
    let e1x = cx - bx;
    let e1y = cy - by;
    let e2x = ax - cx;
    let e2y = ay - cy;
    let v0x = px - ax;
    let v0y = py - ay;
    let v1x = px - bx;
    let v1y = py - by;
    let v2x = px - cx;
    let v2y = py - cy;
    let t0 = clamp((v0x * e0x + v0y * e0y) / (e0x * e0x + e0y * e0y), 0.0, 1.0);
    let t1 = clamp((v1x * e1x + v1y * e1y) / (e1x * e1x + e1y * e1y), 0.0, 1.0);
    let t2 = clamp((v2x * e2x + v2y * e2y) / (e2x * e2x + e2y * e2y), 0.0, 1.0);
    let s = sign_js(e0x * e2y - e0y * e2x);
    let dx0 = v0x - e0x * t0;
    let dy0 = v0y - e0y * t0;
    let d0 = dx0 * dx0 + dy0 * dy0;
    let s0 = s * (v0x * e0y - v0y * e0x);
    let dx1 = v1x - e1x * t1;
    let dy1 = v1y - e1y * t1;
    let d1 = dx1 * dx1 + dy1 * dy1;
    let s1 = s * (v1x * e1y - v1y * e1x);
    let dx2 = v2x - e2x * t2;
    let dy2 = v2y - e2y * t2;
    let d2 = dx2 * dx2 + dy2 * dy2;
    let s2 = s * (v2x * e2y - v2y * e2x);
    -d0.min(d1).min(d2).sqrt() * sign_js(s0.min(s1).min(s2))
}

#[inline]
fn rot_z_coords(x: f32, y: f32, deg: f32) -> (f32, f32) {
    let rad = -deg * DEG_TO_RAD;
    let (sn, cs) = rad.sin_cos();
    (x * cs - y * sn, x * sn + y * cs)
}

/// Evaluates the exact 3D signed distance field for any of the 16 Fabushi Prism objects.
pub fn eval_prism_sdf(shape: PrismShapeId, x: f32, y: f32, z: f32) -> f32 {
    match shape {
        PrismShapeId::Bell => {
            let dome = smin2(
                smin2(
                    sd_ellipsoid(x, y, z, [0.0, 0.24, 0.0], [0.54, 0.50, 0.54]),
                    sd_round_cone(x, y, z, [0.0, 0.24, 0.0], [0.0, -0.34, 0.0], 0.52, 0.72),
                    0.12,
                ),
                sd_torus_xz(x, y, z, [0.0, -0.34, 0.0], 0.68, 0.16),
                0.12,
            );
            let cut = smax2(dome, -0.46 - y, 0.06);
            let ring = sd_torus_xy(x, y, z, [0.0, 0.80, 0.0], 0.15, 0.075);
            let clapper = sd_sphere(x, y, z, [0.0, -0.62, 0.0], 0.21);
            smin2(smin2(cut, ring, 0.05), clapper, 0.05)
        }
        PrismShapeId::Paperplane => {
            let (rx, ry) = rot_z_coords(x, y, -4.0);
            let wing2 = smax2(
                sd_tri_2d(rx, ry, -0.86, 0.16, 0.94, 0.36, -0.04, -0.68),
                -sd_tri_2d(rx, ry, -0.98, -0.06, -0.08, -0.08, -0.58, -0.82),
                0.10,
            );
            let wing = extrude_2d(wing2, z, 0.12, 0.13);
            let spine = sd_round_cone(
                rx,
                ry,
                z,
                [-0.34, -0.20, 0.0],
                [0.80, 0.32, 0.04],
                0.16,
                0.10,
            );
            smin2(wing, spine, 0.06)
        }
        PrismShapeId::Lantern => {
            let rib = 0.028 * (6.0 * z.atan2(x)).cos() * (1.0 - clamp(y.abs() / 0.65, 0.0, 1.0));
            let body = sd_ellipsoid(x, y, z, [0.0, 0.02, 0.0], [0.84, 0.64, 0.76]) + rib;
            let cap_top = sd_round_box(x, y, z, [0.0, 0.66, 0.0], [0.26, 0.10, 0.26], 0.07);
            let hook = sd_torus_xy(x, y, z, [0.0, 0.84, 0.0], 0.12, 0.06);
            let cap_bot = sd_round_box(x, y, z, [0.0, -0.62, 0.0], [0.25, 0.10, 0.25], 0.07);
            let tassel = sd_round_cone(x, y, z, [0.0, -0.74, 0.0], [0.0, -0.92, 0.0], 0.07, 0.14);
            let d = smin2(body, cap_top, 0.05);
            let d = smin2(d, hook, 0.05);
            let d = smin2(d, cap_bot, 0.05);
            smin2(d, tassel, 0.05)
        }
        PrismShapeId::Mushroom => {
            let cap = smax2(
                sd_ellipsoid(x, y, z, [0.0, 0.08, 0.0], [0.92, 0.74, 0.86]),
                -0.06 - y,
                0.08,
            );
            let rim = sd_torus_xz(x, y, z, [0.0, 0.04, 0.0], 0.68, 0.22);
            let stem = sd_round_cone(x, y, z, [0.0, -0.04, 0.0], [0.0, -0.66, 0.0], 0.36, 0.44);
            smin2(smin2(cap, rim, 0.08), stem, 0.08)
        }
        PrismShapeId::Rocket => {
            let hull = smax2(
                sd_ellipsoid(x, y, z, [0.0, 0.14, 0.0], [0.56, 0.78, 0.56]),
                -0.52 - y,
                0.08,
            );
            let fins_xy_2d = smin2(
                sd_tri_2d(x, y, -0.34, 0.04, -0.84, -0.62, -0.22, -0.44),
                sd_tri_2d(x, y, 0.34, 0.04, 0.22, -0.44, 0.84, -0.62),
                0.04,
            );
            let fins_xy = extrude_2d(fins_xy_2d, z, 0.07, 0.09);
            let fin_z_2d = sd_tri_2d(z, y, -0.34, 0.04, -0.78, -0.60, -0.22, -0.42);
            let fin_z = extrude_2d(fin_z_2d, x, 0.07, 0.09);
            let nozzle = sd_torus_xz(x, y, z, [0.0, -0.52, 0.0], 0.26, 0.12);
            let d = smin2(hull, fins_xy, 0.06);
            let d = smin2(d, fin_z, 0.06);
            smin2(d, nozzle, 0.06)
        }
        PrismShapeId::Teacup => {
            let cup = smax2(
                sd_ellipsoid(x, y, z, [0.08, -0.02, 0.0], [0.74, 0.70, 0.72]),
                y - 0.34,
                0.08,
            );
            let handle = sd_torus_xy(x, y, z, [-0.64, -0.04, 0.0], 0.27, 0.11);
            let lip = sd_torus_xz(x, y, z, [0.08, 0.28, 0.0], 0.58, 0.10);
            let base = sd_torus_xz(x, y, z, [0.08, -0.60, 0.0], 0.36, 0.12);
            let d = smin2(cup, handle, 0.07);
            let d = smin2(d, lip, 0.07);
            smin2(d, base, 0.07)
        }
        PrismShapeId::Teapot => {
            let body = sd_ellipsoid(x, y, z, [0.0, -0.14, 0.0], [0.74, 0.58, 0.68]);
            let lid = sd_ellipsoid(x, y, z, [0.0, 0.36, 0.0], [0.44, 0.16, 0.42]);
            let knob = sd_sphere(x, y, z, [0.0, 0.58, 0.0], 0.16);
            let spout = sd_capsule(x, y, z, [0.52, -0.18, 0.04], [0.92, 0.18, 0.08], 0.14);
            let handle = sd_torus_xy(x, y, z, [-0.68, -0.08, 0.0], 0.28, 0.11);
            let d = smin2(body, lid, 0.08);
            let d = smin2(d, knob, 0.08);
            let d = smin2(d, spout, 0.08);
            smin2(d, handle, 0.08)
        }
        PrismShapeId::Boat => {
            let hull = sd_tri_2d(x, y, -0.92, -0.04, -0.58, -0.56, 0.58, -0.56)
                .min(sd_tri_2d(x, y, -0.92, -0.04, 0.58, -0.56, 0.92, -0.04));
            let sail = sd_tri_2d(x, y, 0.0, 0.64, -0.50, -0.14, 0.50, -0.14);
            extrude_2d(smin2(hull, sail, 0.08), z, 0.18, 0.14)
        }
        PrismShapeId::Crown => {
            let band = (x.abs() - 0.66).max((y + 0.30).abs() - 0.24);
            let peaks = sd_tri_2d(x, y, -0.68, -0.34, -0.80, 0.36, -0.18, -0.18)
                .min(sd_tri_2d(x, y, -0.36, -0.22, 0.0, 0.50, 0.36, -0.22))
                .min(sd_tri_2d(x, y, 0.18, -0.18, 0.80, 0.36, 0.68, -0.34));
            let body = extrude_2d(smin2(band, peaks, 0.10), z, 0.20, 0.14);
            let orb_l = sd_sphere(x, y, z, [-0.82, 0.48, 0.0], 0.13);
            let orb_c = sd_sphere(x, y, z, [0.0, 0.62, 0.0], 0.15);
            let orb_r = sd_sphere(x, y, z, [0.82, 0.48, 0.0], 0.13);
            let d = smin2(body, orb_l, 0.06);
            let d = smin2(d, orb_c, 0.06);
            smin2(d, orb_r, 0.06)
        }
        PrismShapeId::Balloon => {
            let (rx, ry) = rot_z_coords(x, y, -8.0);
            let bulb = smin2(
                sd_sphere(rx, ry, z, [0.0, 0.22, 0.0], 0.72),
                sd_round_cone(rx, ry, z, [0.0, 0.10, 0.0], [0.0, -0.54, 0.0], 0.56, 0.12),
                0.24,
            );
            let knot = extrude_2d(
                sd_tri_2d(rx, ry, 0.0, -0.56, -0.20, -0.84, 0.20, -0.84),
                z,
                0.06,
                0.06,
            );
            smin2(bulb, knot, 0.06)
        }
        PrismShapeId::Umbrella => {
            let canopy = smax2(
                sd_ellipsoid(x, y, z, [0.0, 0.02, 0.0], [0.94, 0.74, 0.82]),
                -0.02 - y,
                0.07,
            );
            let rim = sd_torus_xz(x, y, z, [0.0, 0.04, 0.0], 0.72, 0.18);
            let finial = sd_capsule(x, y, z, [0.0, 0.68, 0.0], [0.0, 0.88, 0.0], 0.08);
            let shaft = sd_capsule(x, y, z, [0.0, 0.0, 0.0], [0.0, -0.62, 0.0], 0.10);
            let hook = smax2(
                sd_torus_xy(x, y, z, [-0.19, -0.62, 0.0], 0.19, 0.10),
                y + 0.62,
                0.02,
            );
            let d = smin2(canopy, rim, 0.06);
            let d = smin2(d, finial, 0.06);
            let d = smin2(d, shaft, 0.06);
            smin2(d, hook, 0.06)
        }
        PrismShapeId::Prism => {
            let p = 1.38_f32;
            let sum = (x / 0.76).abs().powf(p)
                + (y / 0.96).abs().powf(p)
                + (z / 0.68).abs().powf(p);
            (sum.powf(1.0 / p) - 1.0) * 0.62
        }
        PrismShapeId::Earphone => {
            let head = sd_ellipsoid(x, y, z, [0.0, -0.10, 0.0], [0.64, 0.60, 0.60]);
            let band = smax2(
                sd_torus_xy(x, y, z, [0.0, -0.04, 0.0], 0.74, 0.13),
                -0.12 - y,
                0.04,
            );
            let cup_l = sd_ellipsoid(x, y, z, [-0.74, -0.12, 0.0], [0.22, 0.34, 0.30]);
            let cup_r = sd_ellipsoid(x, y, z, [0.74, -0.12, 0.0], [0.22, 0.34, 0.30]);
            let d = smin2(head, band, 0.05);
            let d = smin2(d, cup_l, 0.05);
            smin2(d, cup_r, 0.05)
        }
        PrismShapeId::Camera => {
            let body = sd_round_box(x, y, z, [0.0, -0.08, 0.0], [0.84, 0.60, 0.42], 0.24);
            let flash = sd_round_box(x, y, z, [-0.24, 0.52, 0.0], [0.30, 0.16, 0.26], 0.12);
            let shutter = sd_capsule(x, y, z, [0.44, 0.48, 0.0], [0.44, 0.58, 0.0], 0.11);
            let lens = smax2(
                sd_ellipsoid(x, y, z, [0.0, -0.08, 0.36], [0.46, 0.46, 0.30]),
                z - 0.56,
                0.08,
            );
            let d = smin2(body, flash, 0.07);
            let d = smin2(d, shutter, 0.07);
            smin2(d, lens, 0.07)
        }
        PrismShapeId::Kite => {
            let (rx, ry) = rot_z_coords(x, y, -8.0);
            let diamond2 = smin2(
                sd_tri_2d(rx, ry, 0.0, 0.88, -0.62, 0.22, 0.62, 0.22),
                sd_tri_2d(rx, ry, -0.62, 0.22, 0.0, -0.52, 0.62, 0.22),
                0.10,
            );
            let body = extrude_2d(diamond2, z, 0.13, 0.13);
            let tail1 = sd_capsule(rx, ry, z, [0.0, -0.46, 0.0], [-0.18, -0.72, 0.0], 0.065);
            let tail2 = sd_capsule(rx, ry, z, [-0.18, -0.72, 0.0], [-0.02, -0.94, 0.0], 0.06);
            let bow = sd_ellipsoid_rot_z(
                rx,
                ry,
                z,
                [-0.16, -0.72, 0.0],
                [0.15, 0.09, 0.09],
                22.0,
            );
            let tip = sd_sphere(rx, ry, z, [-0.02, -0.96, 0.0], 0.10);
            let d = smin2(body, tail1, 0.06);
            let d = smin2(d, tail2, 0.06);
            let d = smin2(d, bow, 0.06);
            smin2(d, tip, 0.06)
        }
        PrismShapeId::Key => {
            let head = sd_ellipsoid(x, y, z, [0.28, 0.28, 0.0], [0.56, 0.56, 0.38]);
            let shaft = sd_capsule(x, y, z, [0.0, 0.0, 0.0], [-0.72, -0.72, 0.0], 0.16);
            let tooth1 = sd_capsule(x, y, z, [-0.34, -0.34, 0.0], [-0.16, -0.54, 0.0], 0.12);
            let tooth2 = sd_capsule(x, y, z, [-0.60, -0.60, 0.0], [-0.42, -0.80, 0.0], 0.12);
            let d = smin2(head, shaft, 0.08);
            let d = smin2(d, tooth1, 0.08);
            smin2(d, tooth2, 0.08)
        }
    }
}

/// Returns the pair of object-space `(x, y)` eye anchors and eye scale multiplier per shape.
pub const fn prism_model_eyes(shape: PrismShapeId) -> ([[f32; 2]; 2], f32) {
    match shape {
        PrismShapeId::Bell => ([[-0.26, 0.04], [0.16, 0.04]], 0.90),
        PrismShapeId::Paperplane => ([[-0.14, 0.04], [0.22, 0.12]], 0.80),
        PrismShapeId::Lantern => ([[-0.28, 0.04], [0.16, 0.04]], 0.94),
        PrismShapeId::Mushroom => ([[-0.28, 0.28], [0.14, 0.28]], 0.90),
        PrismShapeId::Rocket => ([[-0.24, 0.18], [0.16, 0.18]], 0.86),
        PrismShapeId::Teacup => ([[-0.26, -0.08], [0.16, -0.08]], 0.90),
        PrismShapeId::Teapot => ([[-0.24, -0.10], [0.18, -0.10]], 0.88),
        PrismShapeId::Boat => ([[-0.24, -0.26], [0.16, -0.26]], 0.80),
        PrismShapeId::Crown => ([[-0.26, -0.24], [0.18, -0.24]], 0.84),
        PrismShapeId::Balloon => ([[-0.26, 0.18], [0.16, 0.18]], 0.92),
        PrismShapeId::Umbrella => ([[-0.28, 0.28], [0.16, 0.28]], 0.88),
        PrismShapeId::Prism => ([[-0.28, 0.04], [0.10, 0.04]], 0.88),
        PrismShapeId::Earphone => ([[-0.24, -0.08], [0.16, -0.08]], 0.90),
        PrismShapeId::Camera => ([[-0.18, -0.08], [0.14, -0.08]], 0.84),
        PrismShapeId::Kite => ([[-0.22, 0.22], [0.16, 0.22]], 0.82),
        PrismShapeId::Key => ([[0.06, 0.30], [0.38, 0.30]], 0.78),
    }
}

fn view_rotation_matrix() -> [f32; 9] {
    let (sy, cy) = (34.0 * DEG_TO_RAD).sin_cos();
    let (sp, cp) = (16.0 * DEG_TO_RAD).sin_cos();
    let (sr, cr) = (10.0 * DEG_TO_RAD).sin_cos();
    let m00 = cy;
    let m01 = 0.0;
    let m02 = sy;
    let m10 = sp * sy;
    let m11 = cp;
    let m12 = -sp * cy;
    let m20 = -cp * sy;
    let m21 = sp;
    let m22 = cp * cy;
    [
        cr * m00 - sr * m10,
        cr * m01 - sr * m11,
        cr * m02 - sr * m12,
        sr * m00 + cr * m10,
        sr * m01 + cr * m11,
        sr * m02 + cr * m12,
        m20,
        m21,
        m22,
    ]
}

#[inline]
fn to_obj(r: &[f32; 9], vx: f32, vy: f32, vz: f32) -> [f32; 3] {
    [
        r[0] * vx + r[3] * vy + r[6] * vz,
        r[1] * vx + r[4] * vy + r[7] * vz,
        r[2] * vx + r[5] * vy + r[8] * vz,
    ]
}

#[inline]
fn to_view(r: &[f32; 9], ox: f32, oy: f32, oz: f32) -> [f32; 3] {
    [
        r[0] * ox + r[1] * oy + r[2] * oz,
        r[3] * ox + r[4] * oy + r[5] * oz,
        r[6] * ox + r[7] * oy + r[8] * oz,
    ]
}

#[inline]
fn normal_at(shape: PrismShapeId, x: f32, y: f32, z: f32) -> [f32; 3] {
    let e = 1.5e-3_f32;
    let gx = eval_prism_sdf(shape, x + e, y, z) - eval_prism_sdf(shape, x - e, y, z);
    let gy = eval_prism_sdf(shape, x, y + e, z) - eval_prism_sdf(shape, x, y - e, z);
    let gz = eval_prism_sdf(shape, x, y, z + e) - eval_prism_sdf(shape, x, y, z - e);
    let len = (gx * gx + gy * gy + gz * gz).sqrt();
    if len > 1e-6 {
        [gx / len, gy / len, gz / len]
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn surface_at(shape: PrismShapeId, x: f32, y: f32) -> ([f32; 3], [f32; 3]) {
    let mut z = 1.9_f32;
    for _ in 0..48 {
        let d = eval_prism_sdf(shape, x, y, z);
        if d < 2e-4 {
            break;
        }
        z -= d;
        if z < -1.9 {
            break;
        }
    }
    ([x, y, z], normal_at(shape, x, y, z))
}

/// Projected 2D eye ellipse in canonical `0..100` avatar space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrismProjectedEye {
    pub cx: f32,
    pub cy: f32,
    pub w: f32,
    pub h: f32,
    pub tilt: f32,
}

/// Pre-raymarched 3D-SDF normal sprite containing only covered pixels for instant live shading.
#[derive(Debug, Clone)]
pub struct PrismNormalSprite {
    pub shape: PrismShapeId,
    pub res: u32,
    pub eyes: [PrismProjectedEye; 2],
    pub idx: Vec<u32>,
    pub u: Vec<f32>,
    pub v: Vec<f32>,
    pub nx: Vec<f32>,
    pub ny: Vec<f32>,
    pub nz: Vec<f32>,
    pub alpha: Vec<u8>,
}

impl PrismNormalSprite {
    #[inline]
    pub fn count(&self) -> usize {
        self.idx.len()
    }
}

/// Bakes a 3D-SDF `PrismNormalSprite` at `res × res` resolution (canonical 3/4 view `34°, 16°, 10°`).
pub fn bake_prism_normal_sprite(shape: PrismShapeId, res: u32) -> PrismNormalSprite {
    let res = res.clamp(24, 256);
    let r_mat = view_rotation_matrix();

    // Coarse 54x54 bounding scan to frame the 3/4 silhouette cleanly at 88% fill.
    let mut x0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y0 = f32::INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    const SCAN: usize = 54;
    for iy in 0..SCAN {
        let vy = 1.35 - (2.7 * iy as f32) / (SCAN - 1) as f32;
        for ix in 0..SCAN {
            let vx = -1.35 + (2.7 * ix as f32) / (SCAN - 1) as f32;
            if vx * vx + vy * vy > 2.2 {
                continue;
            }
            let mut vz = 1.9_f32;
            for _ in 0..26 {
                let o = to_obj(&r_mat, vx, vy, vz);
                let d = eval_prism_sdf(shape, o[0], o[1], o[2]);
                if d < 0.008 {
                    if vx < x0 {
                        x0 = vx;
                    }
                    if vx > x1 {
                        x1 = vx;
                    }
                    if vy < y0 {
                        y0 = vy;
                    }
                    if vy > y1 {
                        y1 = vy;
                    }
                    break;
                }
                vz -= d;
                if vz < -1.9 {
                    break;
                }
            }
        }
    }

    let cx = if x0.is_finite() && x1.is_finite() {
        (x0 + x1) * 0.5
    } else {
        0.0
    };
    let cy = if y0.is_finite() && y1.is_finite() {
        (y0 + y1) * 0.5
    } else {
        0.0
    };
    let extent = if x0.is_finite() && x1.is_finite() && y0.is_finite() && y1.is_finite() {
        (x1 - x0).max(y1 - y0).max(0.5)
    } else {
        1.75
    };
    let res_f = res as f32;
    let world_per_px = extent / (res_f * 0.88);

    // Project both eye frames along the true 3D surface tangent basis.
    let (eye_anchors, eye_scale) = prism_model_eyes(shape);
    let mut eyes = [PrismProjectedEye {
        cx: 40.0,
        cy: 50.0,
        w: 8.0,
        h: 18.0,
        tilt: 0.0,
    }; 2];
    for (slot, &[ex, ey]) in eye_anchors.iter().enumerate() {
        let (p, n) = surface_at(shape, ex, ey);
        let mut ux = n[2];
        let uy = 0.0_f32;
        let mut uz = -n[0];
        let ul = ux.hypot(uz);
        if ul > 1e-6 {
            ux /= ul;
            uz /= ul;
        }
        let vx = n[1] * uz - n[2] * uy;
        let vy = n[2] * ux - n[0] * uz;
        let vz = n[0] * uy - n[1] * ux;
        let vp = to_view(&r_mat, p[0], p[1], p[2]);
        let vn = to_view(&r_mat, n[0], n[1], n[2]);
        let vu = to_view(&r_mat, ux, uy, uz);
        let vv = to_view(&r_mat, vx, vy, vz);
        eyes[slot] = PrismProjectedEye {
            cx: 50.0 + ((vp[0] - cx) / (world_per_px * res_f)) * 100.0,
            cy: 50.0 - ((vp[1] - cy) / (world_per_px * res_f)) * 100.0,
            w: 10.0 * eye_scale * vu[0].hypot(vu[1]) * clamp(vn[2] / 0.15, 0.0, 1.0),
            h: 23.0 * eye_scale * vv[0].hypot(vv[1]),
            tilt: vv[0].atan2(vv[1]),
        };
    }

    let est_cap = ((res as usize) * (res as usize)) / 2;
    let mut idx = Vec::with_capacity(est_cap);
    let mut u = Vec::with_capacity(est_cap);
    let mut v = Vec::with_capacity(est_cap);
    let mut nx = Vec::with_capacity(est_cap);
    let mut ny = Vec::with_capacity(est_cap);
    let mut nz = Vec::with_capacity(est_cap);
    let mut alpha = Vec::with_capacity(est_cap);

    for py in 0..res {
        let vy = cy + (res_f * 0.5 - (py as f32 + 0.5)) * world_per_px;
        let v_norm = py as f32 / res_f;
        for px in 0..res {
            let vx = cx + (px as f32 + 0.5 - res_f * 0.5) * world_per_px;
            if vx * vx + vy * vy > 2.25 {
                continue;
            }
            let mut vz = 1.9_f32;
            let mut hit = false;
            let mut min_d = 999.0_f32;
            for _ in 0..38 {
                let o = to_obj(&r_mat, vx, vy, vz);
                let d = eval_prism_sdf(shape, o[0], o[1], o[2]);
                if d < min_d {
                    min_d = d;
                }
                if d < 0.002 {
                    hit = true;
                    break;
                }
                vz -= d;
                if vz < -1.9 {
                    break;
                }
            }
            let cov = if hit {
                1.0
            } else {
                clamp(1.0 - min_d / (world_per_px * 1.3), 0.0, 1.0)
            };
            if cov <= 0.01 {
                continue;
            }
            let o = to_obj(&r_mat, vx, vy, vz);
            let on = normal_at(shape, o[0], o[1], o[2]);
            let vn = to_view(&r_mat, on[0], on[1], on[2]);
            idx.push((py * res + px) * 4);
            u.push(px as f32 / res_f);
            v.push(v_norm);
            nx.push(vn[0]);
            ny.push(vn[1]);
            nz.push(clamp(vn[2], 0.0, 1.0));
            alpha.push((cov * 255.0).round() as u8);
        }
    }

    PrismNormalSprite {
        shape,
        res,
        eyes,
        idx,
        u,
        v,
        nx,
        ny,
        nz,
        alpha,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_16_prism_sdfs_bake_balanced_coverage_and_in_bounds_eyes() {
        for shape in PrismShapeId::ALL {
            let sprite = bake_prism_normal_sprite(shape, 64);
            let ratio = sprite.count() as f32 / (64.0 * 64.0);
            assert!(
                (0.20..=0.72).contains(&ratio),
                "{shape:?}: active pixel coverage {ratio:.3} out of [0.20, 0.72]"
            );
            for (ei, eye) in sprite.eyes.iter().enumerate() {
                assert!(
                    (18.0..=82.0).contains(&eye.cx) && (18.0..=82.0).contains(&eye.cy),
                    "{shape:?} eye {ei} out of safe bounds: ({:.1}, {:.1})",
                    eye.cx,
                    eye.cy
                );
                assert!(
                    eye.w >= 4.0 && eye.h >= 12.0,
                    "{shape:?} eye {ei} too small: {:.1}x{:.1}",
                    eye.w,
                    eye.h
                );
            }
            // Left eye must project strictly left of right eye
            assert!(
                sprite.eyes[0].cx < sprite.eyes[1].cx,
                "{shape:?}: left eye cx ({:.1}) must be < right eye cx ({:.1})",
                sprite.eyes[0].cx,
                sprite.eyes[1].cx
            );
        }
    }
}
