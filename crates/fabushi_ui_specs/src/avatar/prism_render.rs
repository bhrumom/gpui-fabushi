//! Pure-Rust RGBA Compositor, SDF-Lidded Cutout Eye Rasterizer, Confetti, and State Accents
//! for Fabushi Prism 3D-SDF Avatars (zero GPUI dependency).

use image::{Rgba, RgbaImage};

use super::prism_catalog::{PRISM_SAFE_MARGIN, PrismColorId, PrismFinish};
use super::prism_motion::{
    PrismAccentKind, PrismEyeFace, PrismFramePose, PrismMotionInput, sample_prism_pose,
};
use super::prism_sdf::PrismNormalSprite;
use super::prism_shader::{STOPS_PRISM_RAINBOW, clamp01, sample_stops, shade_sprite_buffer};

const CONFETTI_RGB: [[u8; 3]; 6] = [
    [255, 34, 132],
    [255, 153, 0],
    [255, 230, 25],
    [18, 242, 164],
    [0, 212, 255],
    [155, 77, 255],
];

#[derive(Clone, Copy)]
pub(crate) enum EyeKind {
    Capsule {
        w: f32,
        h: f32,
        dx: f32,
        dy: f32,
        top: f32,
        top_tilt: f32,
        bottom: f32,
        bottom_tilt: f32,
        bottom_curve: f32,
    },
    Arch,
    Rest,
    Cross,
}

const DEFAULT_CAP: EyeKind = EyeKind::Capsule {
    w: 1.0,
    h: 1.0,
    dx: 0.0,
    dy: 0.0,
    top: 0.0,
    top_tilt: 0.0,
    bottom: 0.0,
    bottom_tilt: 0.0,
    bottom_curve: 0.0,
};

pub(crate) fn face_eye_defs(face: PrismEyeFace) -> [EyeKind; 2] {
    let cap = |w, h, dx, dy, top, top_tilt, bottom, bottom_tilt, bottom_curve| EyeKind::Capsule {
        w,
        h,
        dx,
        dy,
        top,
        top_tilt,
        bottom,
        bottom_tilt,
        bottom_curve,
    };
    match face {
        PrismEyeFace::Neutral => [DEFAULT_CAP, DEFAULT_CAP],
        PrismEyeFace::Wide => {
            let e = cap(1.1, 1.12, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            [e, e]
        }
        PrismEyeFace::Surprised => {
            let e = cap(1.2, 1.2, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            [e, e]
        }
        PrismEyeFace::Focus => {
            let e = cap(1.0, 0.98, 0.0, 0.0, 0.30, 0.0, 0.0, 0.0, 0.0);
            [e, e]
        }
        PrismEyeFace::Think => [
            cap(1.0, 1.0, 0.0, 0.0, 0.06, 0.0, 0.20, 8.0, 0.0),
            cap(1.0, 1.0, 0.0, 0.0, 0.16, 0.0, 0.26, 8.0, 0.0),
        ],
        PrismEyeFace::Curious => [
            cap(1.08, 1.1, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
            cap(0.92, 0.86, 0.0, 0.0, 0.18, -8.0, 0.0, 0.0, 0.0),
        ],
        PrismEyeFace::Content => {
            let e = cap(1.08, 0.70, 0.0, 0.08, 0.0, 0.0, 0.08, 0.0, 0.06);
            [e, e]
        }
        PrismEyeFace::Sleepy => {
            let e = cap(1.0, 1.0, 0.0, 0.0, 0.58, 10.0, 0.0, 0.0, 0.0);
            [e, e]
        }
        PrismEyeFace::Worried => {
            let e = cap(1.0, 0.95, 0.0, 0.0, 0.24, 18.0, 0.0, 0.0, 0.0);
            [e, e]
        }
        PrismEyeFace::Determined => {
            let e = cap(1.0, 1.0, 0.0, 0.0, 0.28, -16.0, 0.0, 0.0, 0.0);
            [e, e]
        }
        PrismEyeFace::Happy => [EyeKind::Arch, EyeKind::Arch],
        PrismEyeFace::Asleep => [EyeKind::Rest, EyeKind::Rest],
        PrismEyeFace::Wink => [
            EyeKind::Arch,
            cap(1.04, 1.04, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
        ],
        PrismEyeFace::Dizzy => [EyeKind::Cross, EyeKind::Cross],
    }
}

#[inline]
fn smax2_f(a: f32, b: f32, k: f32) -> f32 {
    if k <= 0.0 {
        return a.max(b);
    }
    let h = (k - (a - b).abs()).max(0.0) / k;
    a.max(b) + h * h * k * 0.25
}

#[inline]
fn lid_eval(y0: f32, slope: f32, bow: f32, width: f32, x: f32) -> (f32, f32) {
    let k = (2.0 * x) / width.max(1e-4);
    let y = y0 + slope * x - bow * (1.0 - k * k).max(0.0);
    let tilt = slope
        + if k.abs() < 1.0 {
            (8.0 * bow * x) / (width * width).max(1e-4)
        } else {
            0.0
        };
    (y, tilt)
}

#[inline]
fn seg_dist_2d(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len2 = abx * abx + aby * aby;
    let t = if len2 > 1e-8 {
        ((px - ax) * abx + (py - ay) * aby) / len2
    } else {
        0.0
    }
    .clamp(0.0, 1.0);
    (px - (ax + abx * t)).hypot(py - (ay + aby * t))
}

pub(crate) fn eval_eye_sdf(
    kind: EyeKind,
    w_base: f32,
    h_base: f32,
    side: f32,
    closed: f32,
    x: f32,
    y: f32,
) -> f32 {
    let (y_eval, blink_scale) = if closed > 0.001 {
        let half_h = h_base * 0.5;
        let pivot = -half_h + h_base * 0.62;
        let slit = (0.20 * w_base / h_base.max(1e-4)).min(1.0);
        let k = (1.0 - closed.clamp(0.0, 1.0) * (1.0 - slit)).max(0.06);
        (pivot + (y - pivot) / k, k)
    } else {
        (y, 1.0)
    };

    let d_raw = match kind {
        EyeKind::Capsule {
            w,
            h,
            dx,
            dy,
            top,
            top_tilt,
            bottom,
            bottom_tilt,
            bottom_curve,
        } => {
            let ew = (w_base * w).max(1.0);
            let eh = (h_base * h).max(1.0);
            let lx = x - dx * w_base;
            let ly = y_eval - dy * h_base;
            let r = ew * 0.5;
            let a = (eh * 0.5 - r).max(0.0);
            let ry = r.min(eh * 0.5).max(0.5);
            let mut d = if a > 0.0 {
                lx.hypot((ly.abs() - a).max(0.0)) - r
            } else {
                ((lx / r).hypot(ly / ry) - 1.0) * ry
            };
            let inner = -side;
            if top > 0.0 {
                let y0 = -eh * 0.5 + top * eh;
                let slope = (top_tilt * std::f32::consts::PI / 180.0).tan() * -inner;
                let max_l = lid_eval(y0, slope, 0.0, ew, -r)
                    .0
                    .max(lid_eval(y0, slope, 0.0, ew, 0.0).0)
                    .max(lid_eval(y0, slope, 0.0, ew, r).0);
                let k_top = (max_l + eh * 0.5).max(0.0).min(0.6 * ew);
                let (ly_lid, tilt) = lid_eval(y0, slope, 0.0, ew, lx);
                let d_lid = (ly_lid - ly) / 1.0_f32.hypot(tilt);
                d = smax2_f(d, d_lid, k_top);
            }
            if bottom > 0.0 {
                let y0 = eh * 0.5 - bottom * eh;
                let slope = (bottom_tilt * std::f32::consts::PI / 180.0).tan() * -inner;
                let bow = bottom_curve * eh;
                let min_l = lid_eval(y0, slope, bow, ew, -r)
                    .0
                    .min(lid_eval(y0, slope, bow, ew, 0.0).0)
                    .min(lid_eval(y0, slope, bow, ew, r).0);
                let k_bot = (eh * 0.5 - min_l).max(0.0).min(0.6 * ew);
                let (ly_lid, tilt) = lid_eval(y0, slope, bow, ew, lx);
                let d_lid = -(ly_lid - ly) / 1.0_f32.hypot(tilt);
                d = smax2_f(d, d_lid, k_bot);
            }
            d
        }
        EyeKind::Arch => {
            let mut min_d = f32::INFINITY;
            let (x0, y0) = (-0.60 * w_base, 0.10 * h_base);
            let (cx, cy) = (0.0_f32, -0.30 * h_base);
            let (x1, y1) = (0.60 * w_base, 0.10 * h_base);
            let (mut px, mut py) = (x0, y0);
            for step in 1..=8 {
                let t = step as f32 / 8.0;
                let m = 1.0 - t;
                let nx = m * m * x0 + 2.0 * m * t * cx + t * t * x1;
                let ny = m * m * y0 + 2.0 * m * t * cy + t * t * y1;
                min_d = min_d.min(seg_dist_2d(x, y_eval, px, py, nx, ny));
                px = nx;
                py = ny;
            }
            min_d - 0.24 * w_base
        }
        EyeKind::Rest => {
            let mut min_d = f32::INFINITY;
            let (x0, y0) = (-0.58 * w_base, 0.02 * h_base);
            let (cx, cy) = (0.0_f32, 0.26 * h_base);
            let (x1, y1) = (0.58 * w_base, 0.02 * h_base);
            let (mut px, mut py) = (x0, y0);
            for step in 1..=8 {
                let t = step as f32 / 8.0;
                let m = 1.0 - t;
                let nx = m * m * x0 + 2.0 * m * t * cx + t * t * x1;
                let ny = m * m * y0 + 2.0 * m * t * cy + t * t * y1;
                min_d = min_d.min(seg_dist_2d(x, y_eval, px, py, nx, ny));
                px = nx;
                py = ny;
            }
            min_d - 0.19 * w_base
        }
        EyeKind::Cross => {
            let r = 0.62 * w_base;
            let d1 = seg_dist_2d(x, y_eval, -r, -r, r, r);
            let d2 = seg_dist_2d(x, y_eval, -r, r, r, -r);
            d1.min(d2) - 0.18 * w_base
        }
    };
    d_raw * blink_scale.sqrt()
}

#[inline]
pub(crate) fn sample_bilinear(buf: &[u8], res: usize, fx: f32, fy: f32) -> [f32; 4] {
    if fx < -0.5 || fy < -0.5 || fx > res as f32 - 0.5 || fy > res as f32 - 0.5 {
        return [0.0; 4];
    }
    let cx = fx.clamp(0.0, (res - 1) as f32);
    let cy = fy.clamp(0.0, (res - 1) as f32);
    let x0 = cx.floor() as usize;
    let y0 = cy.floor() as usize;
    let x1 = (x0 + 1).min(res - 1);
    let y1 = (y0 + 1).min(res - 1);
    let tx = cx - x0 as f32;
    let ty = cy - y0 as f32;

    let fetch = |x: usize, y: usize| -> [f32; 4] {
        let o = (y * res + x) * 4;
        let a = f32::from(buf[o + 3]) / 255.0;
        [
            f32::from(buf[o]) * a,
            f32::from(buf[o + 1]) * a,
            f32::from(buf[o + 2]) * a,
            a,
        ]
    };
    let c00 = fetch(x0, y0);
    let c10 = fetch(x1, y0);
    let c01 = fetch(x0, y1);
    let c11 = fetch(x1, y1);
    let mut out = [0.0; 4];
    for ch in 0..4 {
        let top = c00[ch] + (c10[ch] - c00[ch]) * tx;
        let bot = c01[ch] + (c11[ch] - c01[ch]) * tx;
        out[ch] = top + (bot - top) * ty;
    }
    if out[3] > 1e-4 {
        out[0] /= out[3];
        out[1] /= out[3];
        out[2] /= out[3];
    }
    out
}

#[inline]
pub(crate) fn blend_over_pixel(img: &mut RgbaImage, x: i32, y: i32, col: [u8; 3], alpha: f32) {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 || alpha <= 0.002 {
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let dst = img.get_pixel(x as u32, y as u32).0;
    let da = f32::from(dst[3]) / 255.0;
    let out_a = a + da * (1.0 - a);
    if out_a <= 1e-4 {
        return;
    }
    let inv = da * (1.0 - a);
    let r = (f32::from(col[0]) * a + f32::from(dst[0]) * inv) / out_a;
    let g = (f32::from(col[1]) * a + f32::from(dst[1]) * inv) / out_a;
    let b = (f32::from(col[2]) * a + f32::from(dst[2]) * inv) / out_a;
    img.put_pixel(
        x as u32,
        y as u32,
        Rgba([
            r.round().clamp(0.0, 255.0) as u8,
            g.round().clamp(0.0, 255.0) as u8,
            b.round().clamp(0.0, 255.0) as u8,
            (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
        ]),
    );
}

/// Composites `col` *behind* existing content (`destination-over`).
#[inline]
pub(crate) fn blend_under_pixel(img: &mut RgbaImage, x: i32, y: i32, col: [u8; 3], alpha: f32) {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 || alpha <= 0.002 {
        return;
    }
    let dst = img.get_pixel(x as u32, y as u32).0;
    let da = f32::from(dst[3]) / 255.0;
    let sa = alpha.clamp(0.0, 1.0) * (1.0 - da);
    if sa <= 0.002 {
        return;
    }
    let out_a = da + sa;
    let r = (f32::from(dst[0]) * da + f32::from(col[0]) * sa) / out_a;
    let g = (f32::from(dst[1]) * da + f32::from(col[1]) * sa) / out_a;
    let b = (f32::from(dst[2]) * da + f32::from(col[2]) * sa) / out_a;
    img.put_pixel(
        x as u32,
        y as u32,
        Rgba([
            r.round().clamp(0.0, 255.0) as u8,
            g.round().clamp(0.0, 255.0) as u8,
            b.round().clamp(0.0, 255.0) as u8,
            (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
        ]),
    );
}

fn draw_confetti_under(img: &mut RgbaImage, bt: f32, seed: u32, scale: f32, origin: f32) {
    let alpha = (bt / 0.06).min(1.0) * ((1.65 - bt) / 0.45).clamp(0.0, 1.0);
    if alpha <= 0.01 {
        return;
    }
    let drag = 2.4_f32;
    let flight = (1.0 - (-drag * bt).exp()) / drag;
    let fall = 0.5 * 75.0 * bt * bt;
    let mut s = seed;
    let mut next_rng = || -> f32 {
        s = s.wrapping_add(0x6D2B_79F5);
        let mut t = (s ^ (s >> 15)).wrapping_mul(1 | s);
        t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
        ((t ^ (t >> 14)) as f32) / 4_294_967_296.0
    };
    for i in 0..16 {
        let angle = -std::f32::consts::FRAC_PI_2 + (next_rng() * 2.0 - 1.0) * 1.15;
        let speed = 82.0 + next_rng() * 52.0;
        let spin = (next_rng() * 2.0 - 1.0) * 9.0;
        let tilt = next_rng() * std::f32::consts::PI;
        let vx = 50.0 + angle.cos() * speed * flight;
        let vy = 42.0 + angle.sin() * speed * flight + fall;
        let col = CONFETTI_RGB[i % CONFETTI_RGB.len()];
        let (sn, cs) = (tilt + spin * bt).sin_cos();
        let hw = (2.3 * (bt * 13.0 + tilt).cos().abs().max(0.25)) * scale;
        let hh = 1.45 * scale;
        let cx = origin + vx * scale;
        let cy = origin + vy * scale;
        let rad = (hw.hypot(hh) + 1.5).ceil() as i32;
        for py in (cy.floor() as i32 - rad)..=(cy.ceil() as i32 + rad) {
            for px in (cx.floor() as i32 - rad)..=(cx.ceil() as i32 + rad) {
                let dx = px as f32 + 0.5 - cx;
                let dy = py as f32 + 0.5 - cy;
                let lx = dx * cs + dy * sn;
                let ly = -dx * sn + dy * cs;
                let cov = clamp01(0.5 - (lx.abs() - hw).max(ly.abs() - hh));
                if cov > 0.01 {
                    blend_under_pixel(img, px, py, col, alpha * cov);
                }
            }
        }
    }
}

#[inline]
fn rainbow_accent_color(t: f32) -> [u8; 3] {
    let [r, g, b] = sample_stops(STOPS_PRISM_RAINBOW, t);
    [r as u8, g as u8, b as u8]
}

fn draw_accent_over(
    img: &mut RgbaImage,
    kind: PrismAccentKind,
    t: f32,
    ox: f32,
    oy: f32,
    scale: f32,
    origin: f32,
) {
    let to_px = |vx: f32, vy: f32| {
        (
            origin + (vx + ox * 0.45) * scale,
            origin + (vy + oy * 0.45) * scale,
        )
    };
    match kind {
        PrismAccentKind::None => {}
        PrismAccentKind::Dots => {
            let dots = [(84.0_f32, 16.0_f32, 2.8_f32), (92.0, 10.0, 3.5), (100.0, 4.0, 4.2)];
            for (i, &(vx, vy, vr)) in dots.iter().enumerate() {
                let ph = (t - i as f32 * 0.24).rem_euclid(1.5);
                let k = if ph < 0.9 {
                    0.5 - 0.5 * ((ph / 0.9) * std::f32::consts::TAU).cos()
                } else {
                    0.0
                };
                let a = (t * 2.0).min(1.0).max(0.7) * (0.38 + 0.62 * k);
                let (cx, cy) = to_px(vx, vy - k * 1.5);
                let rad = vr * (0.9 + 0.15 * k) * scale;
                let col = rainbow_accent_color(0.05 + i as f32 * 0.26);
                let r_i = (rad + 1.5).ceil() as i32;
                for py in (cy as i32 - r_i)..=(cy as i32 + r_i) {
                    for px in (cx as i32 - r_i)..=(cx as i32 + r_i) {
                        let cov = clamp01(0.5 - ((px as f32 + 0.5 - cx).hypot(py as f32 + 0.5 - cy) - rad));
                        if cov > 0.01 {
                            blend_over_pixel(img, px, py, col, a * cov);
                        }
                    }
                }
            }
        }
        PrismAccentKind::Zzz => {
            let stroke = (1.35 * scale).max(0.9);
            for i in 0..2 {
                let ph = (t / 2.6 - i as f32 * 0.5).rem_euclid(1.0);
                let sz = (6.2 + ph * 4.2) * scale;
                let (x, y) = to_px(82.0 + ph * 8.0, 18.0 - ph * 14.0);
                let a = (ph * std::f32::consts::PI).sin().max(0.18) * 0.88;
                let col = rainbow_accent_color(0.58 + i as f32 * 0.22);
                let segs = [
                    (x, y, x + sz, y),
                    (x + sz, y, x, y + sz),
                    (x, y + sz, x + sz, y + sz),
                ];
                for py in ((y - stroke - 1.5).floor() as i32)..=((y + sz + stroke + 1.5).ceil() as i32) {
                    for px in ((x - stroke - 1.5).floor() as i32)..=((x + sz + stroke + 1.5).ceil() as i32) {
                        let mut d = f32::INFINITY;
                        for &(ax, ay, bx, by) in &segs {
                            d = d.min(seg_dist_2d(px as f32 + 0.5, py as f32 + 0.5, ax, ay, bx, by));
                        }
                        let cov = clamp01(0.5 - (d - stroke));
                        if cov > 0.01 {
                            blend_over_pixel(img, px, py, col, a * cov);
                        }
                    }
                }
            }
        }
        PrismAccentKind::Sparkle => {
            let k = (t.rem_euclid(1.4) / 1.1).min(1.0);
            let ease = 1.0 - (1.0 - k).powi(3);
            for i in 0..5 {
                let ang = -std::f32::consts::FRAC_PI_2 + (i as f32 - 2.0) * 0.62;
                let reach = 38.0 + 16.0 * ease;
                let (cx, cy) = to_px(50.0 + ang.cos() * reach, 48.0 + ang.sin() * reach * 0.85);
                let r = (if i % 2 == 1 { 4.0 } else { 5.4 })
                    * ((k * 1.3).min(1.0) * std::f32::consts::PI).sin().max(0.35)
                    * scale;
                if r <= 0.5 {
                    continue;
                }
                let col = rainbow_accent_color(i as f32 * 0.19);
                let r_i = (r + 1.5).ceil() as i32;
                for py in (cy as i32 - r_i)..=(cy as i32 + r_i) {
                    for px in (cx as i32 - r_i)..=(cx as i32 + r_i) {
                        let dx = (px as f32 + 0.5 - cx).abs();
                        let dy = (py as f32 + 0.5 - cy).abs();
                        let d = (dx.sqrt() + dy.sqrt()) - r.sqrt();
                        let cov = clamp01(0.5 - d * r.sqrt() * 0.9);
                        if cov > 0.01 {
                            blend_over_pixel(img, px, py, col, 0.94 * cov);
                        }
                    }
                }
            }
        }
    }
}

/// Composites a complete Fabushi Prism avatar frame into a `pixel_size × pixel_size` `RgbaImage`.
///
/// Compositing order strictly preserves transparent cutout eyes:
/// 1. Shaded 3D-SDF body with affine squash/roll/spin transform.
/// 2. Rainbow confetti behind the body (`destination-over`).
/// 3. Smooth SDF-lidded cutout eyes carved to alpha 0 (`destination-out`).
/// 4. State accents (`dots`, `z`, `sparkle`) over top (`source-over`).
pub fn composite_prism_rgba(
    sprite: &PrismNormalSprite,
    pose: &PrismFramePose,
    color: PrismColorId,
    finish: PrismFinish,
    pixel_size: u32,
) -> RgbaImage {
    let sz = pixel_size.clamp(16, 512);
    let mut img = RgbaImage::new(sz, sz);

    let shaded = shade_sprite_buffer(
        sprite,
        color,
        finish,
        pose.phase_shift,
        pose.tilt_x,
        pose.tilt_y,
    );

    let span = 100.0 * (1.0 + 2.0 * PRISM_SAFE_MARGIN);
    let scale = sz as f32 / span;
    let origin = PRISM_SAFE_MARGIN * 100.0 * scale;

    let sy = 1.0 - pose.squash.clamp(-0.35, 0.35);
    let cos_spin = pose.spin_rad.cos();
    let sx = (1.0 / sy) * cos_spin.abs().max(0.14);
    let facing_back = cos_spin < 0.0;
    let roll_rad = pose.roll_deg * (std::f32::consts::PI / 180.0);
    let (sin_r, cos_r) = roll_rad.sin_cos();

    let inv_sx = 1.0 / sx;
    let inv_sy = 1.0 / sy;
    let pivot_x = 50.0 + pose.x;
    let pivot_y = 92.0 + pose.y;
    let sprite_res = sprite.res as usize;
    let sprite_scale = sprite.res as f32 / 100.0;

    // 1. Blit transformed shaded 3D body.
    for py in 0..sz {
        let vy = (py as f32 + 0.5 - origin) / scale;
        let dy = vy - pivot_y;
        for px in 0..sz {
            let vx = (px as f32 + 0.5 - origin) / scale;
            let dx = vx - pivot_x;
            let rx = dx * cos_r + dy * sin_r;
            let ry = -dx * sin_r + dy * cos_r;
            let lx = rx * inv_sx + 50.0;
            let ly = ry * inv_sy + 92.0;
            if lx < -1.0 || ly < -1.0 || lx > 101.0 || ly > 101.0 {
                continue;
            }
            let sample = sample_bilinear(
                &shaded,
                sprite_res,
                lx * sprite_scale - 0.5,
                ly * sprite_scale - 0.5,
            );
            if sample[3] > 0.004 {
                img.put_pixel(
                    px,
                    py,
                    Rgba([
                        sample[0].round().clamp(0.0, 255.0) as u8,
                        sample[1].round().clamp(0.0, 255.0) as u8,
                        sample[2].round().clamp(0.0, 255.0) as u8,
                        (sample[3] * 255.0).round().clamp(0.0, 255.0) as u8,
                    ]),
                );
            }
        }
    }

    // 2. Rainbow confetti behind body (destination-over), strictly BEFORE eye cutout.
    if let Some(bt) = pose.confetti_t {
        draw_confetti_under(&mut img, bt, pose.confetti_seed, scale, origin);
    }

    // 3. Smooth SDF-lidded cutout eyes (destination-out: carves alpha cleanly to transparent).
    if !facing_back {
        let eye_defs = face_eye_defs(pose.face);
        let aa_width = (1.15 / scale).max(0.35);
        for (idx, eye) in sprite.eyes.iter().enumerate() {
            let ex = eye.cx + pose.gaze_x * 0.65;
            let ey = eye.cy + pose.gaze_y * 0.65;
            let (sn_e, cs_e) = eye.tilt.sin_cos();
            let side = if idx == 0 { -1.0 } else { 1.0 };
            let kind = eye_defs[idx];
            let mx = (ex - 50.0) * sx;
            let my = (ey - 92.0) * sy;
            let world_ex = pivot_x + mx * cos_r - my * sin_r;
            let world_ey = pivot_y + mx * sin_r + my * cos_r;
            let cx_px = origin + world_ex * scale;
            let cy_px = origin + world_ey * scale;
            let half_bound = ((eye.w.max(eye.h) * 0.85 * sx.max(sy) + 3.0) * scale).ceil() as i32;
            let x0 = (cx_px.floor() as i32 - half_bound).max(0) as u32;
            let x1 = (cx_px.ceil() as i32 + half_bound).min(sz as i32 - 1) as u32;
            let y0 = (cy_px.floor() as i32 - half_bound).max(0) as u32;
            let y1 = (cy_px.ceil() as i32 + half_bound).min(sz as i32 - 1) as u32;

            for py in y0..=y1 {
                let vy = (py as f32 + 0.5 - origin) / scale;
                let dy = vy - pivot_y;
                for px in x0..=x1 {
                    let cur = img.get_pixel(px, py).0;
                    if cur[3] == 0 {
                        continue;
                    }
                    let vx = (px as f32 + 0.5 - origin) / scale;
                    let dx = vx - pivot_x;
                    let rx = dx * cos_r + dy * sin_r;
                    let ry = -dx * sin_r + dy * cos_r;
                    let lx = rx * inv_sx + 50.0 - ex;
                    let ly = ry * inv_sy + 92.0 - ey;
                    let elx = lx * cs_e + ly * sn_e;
                    let ely = -lx * sn_e + ly * cs_e;
                    let d = eval_eye_sdf(kind, eye.w, eye.h, side, pose.blink_closed, elx, ely);
                    let cut = clamp01(0.5 - d / aa_width);
                    if cut > 0.002 {
                        let new_a = (f32::from(cur[3]) * (1.0 - cut)).round().clamp(0.0, 255.0) as u8;
                        img.put_pixel(px, py, Rgba([cur[0], cur[1], cur[2], new_a]));
                    }
                }
            }
        }
    }

    // 4. State accents over top when large enough to read cleanly.
    if sz >= 36 && pose.accent != PrismAccentKind::None {
        draw_accent_over(&mut img, pose.accent, pose.accent_t, pose.x, pose.y, scale, origin);
    }

    img
}

/// Renders a live frame for a `PrismMotionInput` using a pre-baked `PrismNormalSprite`.
pub fn composite_prism_live_with_sprite(
    sprite: &PrismNormalSprite,
    input: &PrismMotionInput,
    pixel_size: u32,
) -> RgbaImage {
    let pose = sample_prism_pose(input);
    composite_prism_rgba(sprite, &pose, input.color, input.finish, pixel_size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::avatar::prism_catalog::PrismShapeId;
    use crate::avatar::prism_sdf::bake_prism_normal_sprite;
    use crate::avatar::prism_shader::render_prism_swatch_rgba;
    use crate::contracts::avatar::AvatarMood;

    #[test]
    fn prism_renderer_produces_vivid_body_and_transparent_eye_cutouts() {
        let sprite = bake_prism_normal_sprite(PrismShapeId::Bell, 72);
        let input = PrismMotionInput::calm(PrismShapeId::Bell, PrismColorId::PrismRainbow, 0.0);
        let img = composite_prism_live_with_sprite(&sprite, &input, 72);
        assert_eq!(img.dimensions(), (72, 72));
        assert_eq!(img.get_pixel(0, 0).0[3], 0);
        assert_eq!(img.get_pixel(71, 71).0[3], 0);

        let span = 100.0 * (1.0 + 2.0 * PRISM_SAFE_MARGIN);
        let scale = 72.0 / span;
        let origin = PRISM_SAFE_MARGIN * 100.0 * scale;
        for eye in &sprite.eyes {
            let ex = (origin + eye.cx * scale).round() as u32;
            let ey = (origin + eye.cy * scale).round() as u32;
            assert!(
                img.get_pixel(ex, ey).0[3] < 20,
                "eye center ({ex},{ey}) must be carved transparent, got alpha {}",
                img.get_pixel(ex, ey).0[3]
            );
        }

        let mut signatures = std::collections::HashSet::new();
        for col in PrismColorId::ALL {
            let c_in = PrismMotionInput::calm(PrismShapeId::Bell, col, 0.0);
            let out = composite_prism_live_with_sprite(&sprite, &c_in, 48);
            let (mut sum_r, mut sum_g, mut sum_b, mut opaque) = (0u64, 0u64, 0u64, 0usize);
            for p in out.pixels() {
                if p.0[3] > 200 {
                    sum_r += u64::from(p.0[0]);
                    sum_g += u64::from(p.0[1]);
                    sum_b += u64::from(p.0[2]);
                    opaque += 1;
                }
            }
            assert!(opaque > 250, "{col:?} rendered too few opaque pixels: {opaque}");
            signatures.insert((sum_r / opaque as u64, sum_g / opaque as u64, sum_b / opaque as u64));

            let swatch = render_prism_swatch_rgba(col, 24);
            assert_eq!(swatch.get_pixel(0, 0).0[3], 0);
            assert!(swatch.get_pixel(12, 12).0[3] > 240);
        }
        assert!(signatures.len() >= 14, "expected distinct vivid colorways, got {}", signatures.len());
    }

    #[test]
    fn prism_moods_and_confetti_render_without_panics() {
        let sprite = bake_prism_normal_sprite(PrismShapeId::Rocket, 64);
        for mood in [
            AvatarMood::Idle,
            AvatarMood::Connecting,
            AvatarMood::Working,
            AvatarMood::Waiting,
            AvatarMood::Responded,
            AvatarMood::Failed,
            AvatarMood::Asleep,
        ] {
            let mut inp =
                PrismMotionInput::calm(PrismShapeId::Rocket, PrismColorId::ObsidianRainbow, 1.2)
                    .with_mood(mood);
            inp.power_t = Some(0.35);
            inp.poke_stage = 2;
            let img = composite_prism_live_with_sprite(&sprite, &inp, 64);
            assert_eq!(img.dimensions(), (64, 64));
        }
    }
}
