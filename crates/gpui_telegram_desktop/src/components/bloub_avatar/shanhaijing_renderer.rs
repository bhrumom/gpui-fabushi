//! Native GPUI / CPU RGBA8 Live2D 2.5D compositor for Fabushi's 10 Imperial《山海经》Avatars.
//!
//! Renders 100% pure painted art with articulated skeletal/mesh deformation, pixel-locked
//! blinking & cursor-gazing eyes, 3-plane 2.5D parallax (background, beast, foreground golden
//! cloud veil), restrained Pokémon SIR `color-dodge` rainbow foil sheen, and a crisp
//! anti-aliased full-bleed circular mask with directional contour glow rim.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use fabushi_ui_specs::avatar::shanhaijing::{
    SHANHAIJING_CLOUD_ASSET, ShanhaijingBeastId, ShanhaijingBeastSpec, ShanhaijingFramePose,
    ShanhaijingMotionInput, ShanhaijingRigPose, sample_shanhaijing_pose,
};
use parking_lot::Mutex;

use super::plush_felt::{PlushFrameSample, desaturate_rgba_image};

/// Decoded RGBA layer in premultiplied `f32` with a tight alpha bounding box for fast culling.
#[derive(Clone)]
pub struct DecodedShanhaijingLayer {
    pub width: u32,
    pub height: u32,
    pub premul: Vec<[f32; 4]>,
    pub bbox: [f32; 4],
}

impl DecodedShanhaijingLayer {
    fn from_rgba(img: &image::RgbaImage) -> Self {
        let (width, height) = (img.width(), img.height());
        let inv_255 = 1.0_f32 / 255.0;
        let mut premul = Vec::with_capacity((width as usize).saturating_mul(height as usize));
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (width, height, 0_u32, 0_u32);
        let mut any = false;
        for (idx, px) in img.as_raw().chunks_exact(4).enumerate() {
            let a = f32::from(px[3]) * inv_255;
            if a > 0.004 {
                let (x, y) = ((idx as u32) % width, (idx as u32) / width);
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                any = true;
            }
            let s = a * inv_255;
            premul.push([f32::from(px[0]) * s, f32::from(px[1]) * s, f32::from(px[2]) * s, a]);
        }
        let bbox = if any && width > 0 && height > 0 {
            let (iw, ih) = (1.0 / (width as f32), 1.0 / (height as f32));
            [(min_x as f32) * iw, (min_y as f32) * ih, ((max_x + 1) as f32) * iw, ((max_y + 1) as f32) * ih]
        } else {
            [0.0; 4]
        };
        Self { width, height, premul, bbox }
    }

    #[inline]
    fn sample_bilinear(&self, u: f32, v: f32) -> [f32; 4] {
        if self.width == 0 || self.height == 0 || !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
            return [0.0; 4];
        }
        let (w, h) = (self.width as usize, self.height as usize);
        let fx = (u * (w as f32) - 0.5).clamp(0.0, (w - 1) as f32);
        let fy = (v * (h as f32) - 0.5).clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (fx as usize, fy as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (tx, ty) = (fx - (x0 as f32), fy - (y0 as f32));
        let (c00, c10) = (self.premul[y0 * w + x0], self.premul[y0 * w + x1]);
        let (c01, c11) = (self.premul[y1 * w + x0], self.premul[y1 * w + x1]);
        std::array::from_fn(|i| {
            let top = c00[i] + (c10[i] - c00[i]) * tx;
            let bot = c01[i] + (c11[i] - c01[i]) * tx;
            top + (bot - top) * ty
        })
    }
}

/// Asset loader & lazy in-memory cache for `assets/shanhaijing_avatars/`.
pub struct ShanhaijingAssets {
    root_dir: PathBuf,
    available: bool,
    layers: Mutex<HashMap<String, Option<Arc<DecodedShanhaijingLayer>>>>,
}

impl Default for ShanhaijingAssets {
    fn default() -> Self { Self::new() }
}

impl ShanhaijingAssets {
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<ShanhaijingAssets> = OnceLock::new();
        GLOBAL.get_or_init(Self::new)
    }

    pub fn new() -> Self { Self::with_root(Self::discover_root_dir()) }

    pub fn with_root(root_dir: impl Into<PathBuf>) -> Self {
        let root_dir = root_dir.into();
        let available = root_dir.join("dragon/bg.webp").is_file();
        Self { root_dir, available, layers: Mutex::new(HashMap::new()) }
    }

    /// Discovers `assets/shanhaijing_avatars` across Cargo builds, workspace CWD, macOS `.app`
    /// `Contents/Resources/assets/shanhaijing_avatars`, and Windows installer layouts.
    pub fn discover_root_dir() -> PathBuf {
        let manifest_candidate = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/shanhaijing_avatars");
        if manifest_candidate.is_dir() {
            return manifest_candidate;
        }
        if let Ok(cwd) = std::env::current_dir() {
            for rel in ["crates/gpui_telegram_desktop/assets/shanhaijing_avatars", "assets/shanhaijing_avatars"] {
                let candidate = cwd.join(rel);
                if candidate.is_dir() {
                    return candidate;
                }
            }
        }
        if let Ok(exe) = std::env::current_exe() && let Some(parent) = exe.parent() {
            for rel in ["../Resources/assets/shanhaijing_avatars", "assets/shanhaijing_avatars"] {
                let bundle = parent.join(rel);
                if bundle.is_dir() {
                    return bundle;
                }
            }
        }
        manifest_candidate
    }

    pub fn root_dir(&self) -> &Path { &self.root_dir }

    pub fn is_available(&self) -> bool { self.available }

    pub fn beast_available(&self, beast: ShanhaijingBeastId) -> bool {
        self.root_dir.join(beast.as_str()).join("bg.webp").is_file()
    }

    pub fn load_layer(&self, rel_path: &str) -> Option<Arc<DecodedShanhaijingLayer>> {
        if let Some(cached) = self.layers.lock().get(rel_path) {
            return cached.clone();
        }
        let decoded = std::fs::read(self.root_dir.join(rel_path))
            .ok()
            .and_then(|bytes| image::load_from_memory(&bytes).ok())
            .map(|img| Arc::new(DecodedShanhaijingLayer::from_rgba(&img.into_rgba8())));
        self.layers.lock().insert(rel_path.to_owned(), decoded.clone());
        decoded
    }

    fn load_part(&self, beast: ShanhaijingBeastId, part: Option<&str>) -> Option<Arc<DecodedShanhaijingLayer>> {
        self.load_layer(&format!("{}/{}", beast.as_str(), part?))
    }
}

/// 2D affine matrix (`[a, b, c, d, tx, ty]`) in normalized `[0, 1]` Y-down screen coordinates.
#[derive(Debug, Clone, Copy)]
struct Affine2D { a: f32, b: f32, c: f32, d: f32, tx: f32, ty: f32 }

impl Affine2D {
    const IDENTITY: Self = Self { a: 1.0, b: 0.0, c: 0.0, d: 1.0, tx: 0.0, ty: 0.0 };

    #[inline]
    fn translate(tx: f32, ty: f32) -> Self { Self { tx, ty, ..Self::IDENTITY } }

    #[inline]
    fn rotate_around(px: f32, py: f32, angle_rad: f32) -> Self {
        let (s, c) = angle_rad.sin_cos();
        Self { a: c, b: s, c: -s, d: c, tx: px - c * px + s * py, ty: py - s * px - c * py }
    }

    #[inline]
    fn scale_around(px: f32, py: f32, sx: f32, sy: f32) -> Self {
        Self { a: sx, b: 0.0, c: 0.0, d: sy, tx: px * (1.0 - sx), ty: py * (1.0 - sy) }
    }

    #[inline]
    fn then(self, ch: Self) -> Self {
        Self {
            a: self.a * ch.a + self.c * ch.b, b: self.b * ch.a + self.d * ch.b,
            c: self.a * ch.c + self.c * ch.d, d: self.b * ch.c + self.d * ch.d,
            tx: self.a * ch.tx + self.c * ch.ty + self.tx,
            ty: self.b * ch.tx + self.d * ch.ty + self.ty,
        }
    }

    #[inline]
    fn apply(self, x: f32, y: f32) -> (f32, f32) {
        (self.a * x + self.c * y + self.tx, self.b * x + self.d * y + self.ty)
    }

    #[inline]
    fn inverse(self) -> Self {
        let det = self.a * self.d - self.b * self.c;
        if det.abs() <= 1e-8 {
            return Self::IDENTITY;
        }
        let inv = 1.0 / det;
        let (a, b, c, d) = (self.d * inv, -self.b * inv, -self.c * inv, self.a * inv);
        Self { a, b, c, d, tx: -(a * self.tx + c * self.ty), ty: -(b * self.tx + d * self.ty) }
    }

    fn pixel_bounds(self, bbox: [f32; 4], pad: f32, sz: u32) -> (u32, u32, u32, u32) {
        if bbox[2] <= bbox[0] || bbox[3] <= bbox[1] {
            return (0, 0, 0, 0);
        }
        let (u0, v0) = ((bbox[0] - pad).clamp(0.0, 1.0), (bbox[1] - pad).clamp(0.0, 1.0));
        let (u1, v1) = ((bbox[2] + pad).clamp(0.0, 1.0), (bbox[3] + pad).clamp(0.0, 1.0));
        let (mut min_x, mut max_x, mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY);
        for (x, y) in [self.apply(u0, v0), self.apply(u1, v0), self.apply(u0, v1), self.apply(u1, v1)] {
            min_x = min_x.min(x); max_x = max_x.max(x);
            min_y = min_y.min(y); max_y = max_y.max(y);
        }
        let sf = sz as f32;
        (
            ((min_x * sf).floor() - 1.0).clamp(0.0, sf) as u32,
            ((min_y * sf).floor() - 1.0).clamp(0.0, sf) as u32,
            ((max_x * sf).ceil() + 1.0).clamp(0.0, sf) as u32,
            ((max_y * sf).ceil() + 1.0).clamp(0.0, sf) as u32,
        )
    }
}

#[inline]
fn blend_over(dst: &mut [f32; 4], src: [f32; 4]) {
    if src[3] <= 1e-4 {
        return;
    }
    let inv_a = (1.0 - src[3]).clamp(0.0, 1.0);
    for i in 0..4 {
        dst[i] = src[i] + dst[i] * inv_a;
    }
}

fn blit_affine(buf: &mut [[f32; 4]], sz: u32, layer: &DecodedShanhaijingLayer, xform: Affine2D, alpha: f32) {
    if alpha <= 0.002 {
        return;
    }
    let (x0, y0, x1, y1) = xform.pixel_bounds(layer.bbox, 0.01, sz);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let (inv, inv_sz, sz_u) = (xform.inverse(), 1.0 / (sz as f32), sz as usize);
    for py in y0..y1 {
        let v = (py as f32 + 0.5) * inv_sz;
        let row = (py as usize) * sz_u;
        for px in x0..x1 {
            let (su, sv) = inv.apply((px as f32 + 0.5) * inv_sz, v);
            if su < layer.bbox[0] || su > layer.bbox[2] || sv < layer.bbox[1] || sv > layer.bbox[3] {
                continue;
            }
            let mut s = layer.sample_bilinear(su, sv);
            if s[3] <= 1e-4 {
                continue;
            }
            if alpha < 0.998 {
                for ch in &mut s { *ch *= alpha; }
            }
            blend_over(&mut buf[row + (px as usize)], s);
        }
    }
}

/// Seamless premultiplied cross-fade between calm and emote layers (zero mid-morph alpha bleed).
fn blit_morph_pair(
    buf: &mut [[f32; 4]],
    sz: u32,
    calm: &DecodedShanhaijingLayer,
    emote: Option<&DecodedShanhaijingLayer>,
    xform: Affine2D,
    mix: f32,
) {
    let Some(em) = emote else {
        blit_affine(buf, sz, calm, xform, 1.0);
        return;
    };
    if mix <= 0.01 {
        blit_affine(buf, sz, calm, xform, 1.0);
        return;
    }
    if mix >= 0.99 {
        blit_affine(buf, sz, em, xform, 1.0);
        return;
    }
    let union = [
        calm.bbox[0].min(em.bbox[0]), calm.bbox[1].min(em.bbox[1]),
        calm.bbox[2].max(em.bbox[2]), calm.bbox[3].max(em.bbox[3]),
    ];
    let (x0, y0, x1, y1) = xform.pixel_bounds(union, 0.01, sz);
    let (inv, inv_sz, sz_u, inv_m) = (xform.inverse(), 1.0 / (sz as f32), sz as usize, 1.0 - mix);
    for py in y0..y1 {
        let v = (py as f32 + 0.5) * inv_sz;
        let row = (py as usize) * sz_u;
        for px in x0..x1 {
            let (su, sv) = inv.apply((px as f32 + 0.5) * inv_sz, v);
            if su < union[0] || su > union[2] || sv < union[1] || sv > union[3] {
                continue;
            }
            let a = calm.sample_bilinear(su, sv);
            let b = em.sample_bilinear(su, sv);
            let s = std::array::from_fn(|i| a[i] * inv_m + b[i] * mix);
            if s[3] > 1e-4 {
                blend_over(&mut buf[row + (px as usize)], s);
            }
        }
    }
}

fn blit_deformed<F>(
    buf: &mut [[f32; 4]],
    sz: u32,
    layer: &DecodedShanhaijingLayer,
    xform: Affine2D,
    pad: f32,
    inv_warp: F,
) where
    F: Fn(f32, f32) -> (f32, f32),
{
    let (x0, y0, x1, y1) = xform.pixel_bounds(layer.bbox, pad, sz);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let (inv, inv_sz, sz_u) = (xform.inverse(), 1.0 / (sz as f32), sz as usize);
    for py in y0..y1 {
        let v = (py as f32 + 0.5) * inv_sz;
        let row = (py as usize) * sz_u;
        for px in x0..x1 {
            let (lu, lv) = inv.apply((px as f32 + 0.5) * inv_sz, v);
            let (su, sv) = inv_warp(lu, lv);
            if su < layer.bbox[0] || su > layer.bbox[2] || sv < layer.bbox[1] || sv > layer.bbox[3] {
                continue;
            }
            let s = layer.sample_bilinear(su, sv);
            if s[3] > 1e-4 {
                blend_over(&mut buf[row + (px as usize)], s);
            }
        }
    }
}

/// Paints pixel-locked live eyes (radial iris pulse, slit/round pupil, catchlight, blinking lid).
fn paint_live_eyes(
    buf: &mut [[f32; 4]],
    sz: u32,
    spec: &ShanhaijingBeastSpec,
    pose: &ShanhaijingFramePose,
    head_xform: Affine2D,
) {
    let (inv_head, sz_f, sz_u) = (head_xform.inverse(), sz as f32, sz as usize);
    let inv_sz = 1.0 / sz_f;
    let (blink, pulse, gx, gy) = (pose.blink_amt as f32, pose.iris_pulse as f32, pose.gaze_x as f32, pose.gaze_y as f32);

    for e in spec.eyes {
        let (ex, ey, rx, ry) = (e.x as f32, e.y as f32, e.rx as f32, e.ry as f32);
        let (sx_c, sy_c) = head_xform.apply(ex, ey);
        let pad_px = (rx * 1.55).max(ry * 1.55) * sz_f + 3.0;
        let x0 = (sx_c * sz_f - pad_px).floor().clamp(0.0, sz_f) as u32;
        let x1 = (sx_c * sz_f + pad_px).ceil().clamp(0.0, sz_f) as u32;
        let y0 = (sy_c * sz_f - pad_px).floor().clamp(0.0, sz_f) as u32;
        let y1 = (sy_c * sz_f + pad_px).ceil().clamp(0.0, sz_f) as u32;

        let iris = [f32::from(e.iris_rgb[0]) / 255.0, f32::from(e.iris_rgb[1]) / 255.0, f32::from(e.iris_rgb[2]) / 255.0];
        let lid = [f32::from(e.lid_rgb[0]) / 255.0, f32::from(e.lid_rgb[1]) / 255.0, f32::from(e.lid_rgb[2]) / 255.0];
        let glow_r = (rx * 1.45).max(1e-4);
        let (px_c, py_c) = (ex + gx * rx * 0.44, ey + gy * ry * 0.34);
        let min_p = 0.72 * inv_sz;
        let (p_rx, p_ry) = if e.slit {
            ((rx * 0.25).max(min_p * 0.75), (ry * 0.72).max(min_p))
        } else {
            let r = (ry * 0.52).max(min_p);
            (r, r)
        };
        let p_min = p_rx.min(p_ry).max(1e-4);
        let (hi_x, hi_y, hi_r) = (px_c - rx * 0.25, py_c - ry * 0.24, (1.1 * inv_sz).max(ry * 0.30));
        let (lid_rx, lid_ry) = ((rx * 1.18).max(1e-4), (ry * 1.24 * blink).max(1e-4));
        let lid_min = lid_rx.min(lid_ry).max(1e-4);

        for py in y0..y1 {
            let v = (py as f32 + 0.5) * inv_sz;
            let row = (py as usize) * sz_u;
            for px in x0..x1 {
                let (lu, lv) = inv_head.apply((px as f32 + 0.5) * inv_sz, v);
                let cell = &mut buf[row + (px as usize)];
                if pulse > 0.02 {
                    let gd = (lu - ex).hypot(lv - ey) / glow_r;
                    if gd < 1.0 {
                        let w = (1.0 - gd) * (1.0 - gd) * pulse;
                        for c in 0..3 { cell[c] = (cell[c] + iris[c] * w).min(1.0); }
                    }
                }
                if blink < 0.85 {
                    let pd = ((lu - px_c) / p_rx).hypot((lv - py_c) / p_ry);
                    let pc = (0.5 - (pd - 1.0) * p_min * sz_f).clamp(0.0, 1.0);
                    if pc > 1e-4 {
                        let a = pc * 0.88 * (1.0 - blink);
                        blend_over(cell, [0.098 * a, 0.047 * a, 0.020 * a, a]);
                    }
                    let hc = (0.5 - ((lu - hi_x).hypot(lv - hi_y) - hi_r) * sz_f).clamp(0.0, 1.0);
                    if hc > 1e-4 {
                        let a = hc * 0.94 * (1.0 - blink);
                        blend_over(cell, [a, a, a, a]);
                    }
                }
                if blink > 0.02 {
                    let ld = ((lu - ex) / lid_rx).hypot((lv - (ey - ry * 0.08)) / lid_ry);
                    let lc = (0.5 - (ld - 1.0) * lid_min * sz_f).clamp(0.0, 1.0);
                    if lc > 1e-4 {
                        let a = lc * 0.96;
                        blend_over(cell, [lid[0] * a, lid[1] * a, lid[2] * a, a]);
                    }
                }
            }
        }
    }
}

#[inline]
fn sample_sir_foil_gradient(t: f32) -> [f32; 4] {
    if t <= 0.18 || t >= 0.82 {
        return [0.0; 4];
    }
    const S0: [f32; 4] = [1.0, 1.0, 1.0, 0.0];
    const S1: [f32; 4] = [100.0 / 255.0, 220.0 / 255.0, 1.0, 0.26];
    const S2: [f32; 4] = [1.0, 238.0 / 255.0, 135.0 / 255.0, 0.30];
    const S3: [f32; 4] = [1.0, 140.0 / 255.0, 210.0 / 255.0, 0.26];
    let (a, b, f) = if t < 0.38 {
        (S0, S1, (t - 0.18) / 0.20)
    } else if t < 0.50 {
        (S1, S2, (t - 0.38) / 0.12)
    } else if t < 0.62 {
        (S2, S3, (t - 0.50) / 0.12)
    } else {
        (S3, S0, (t - 0.62) / 0.20)
    };
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * f)
}

#[inline]
fn color_dodge_ch(dst: f32, src: f32) -> f32 {
    if src >= 0.996 { 1.0 } else { (dst / (1.0 - src)).min(1.0) }
}

fn composite_rig_layers(
    buf: &mut [[f32; 4]],
    sz: u32,
    spec: &ShanhaijingBeastSpec,
    pose: &ShanhaijingFramePose,
    m_fg: Affine2D,
    assets: &ShanhaijingAssets,
) -> Affine2D {
    let (sec, piv) = (pose.time_sec as f32, spec.pivots);
    match pose.rig {
        ShanhaijingRigPose::Serpent(sp) => {
            let m_body = m_fg.then(Affine2D::translate(0.0, sp.body_y as f32));
            if let Some(body) = assets.load_part(pose.beast, spec.parts.body) {
                let (amp, spd, nx) = (sp.wave_amp as f32, sp.wave_speed as f32, piv.neck_x as f32);
                if amp > 1e-5 {
                    blit_deformed(buf, sz, &body, m_body, amp + 0.025, |lu, lv| {
                        let d0 = ((lu - nx).abs() / 0.45).min(1.0);
                        let u1 = lu - ((lu * 9.5 - sec * spd) * 0.8).cos() * amp * 0.28 * (d0 * d0);
                        let d1 = ((u1 - nx).abs() / 0.45).min(1.0);
                        let w = d1 * d1;
                        let p1 = u1 * 9.5 - sec * spd;
                        let su = lu - (p1 * 0.8).cos() * amp * 0.28 * w;
                        let sy = 1.0 + (p1 + 1.1).sin() * 0.018 * w;
                        (su, 0.5 + (lv - p1.sin() * amp * w - 0.5) / sy)
                    });
                } else {
                    blit_affine(buf, sz, &body, m_body, 1.0);
                }
            }
            if let Some(claw) = assets.load_part(pose.beast, spec.parts.claw) {
                let m_claw = m_body.then(Affine2D::rotate_around(piv.claw.0 as f32, piv.claw.1 as f32, sp.claw_angle as f32));
                blit_affine(buf, sz, &claw, m_claw, 1.0);
            }
            let m_head = m_body
                .then(Affine2D::rotate_around(piv.head.0 as f32, piv.head.1 as f32, sp.head_angle as f32))
                .then(Affine2D::translate(0.0, sp.head_y as f32));
            if let Some(calm) = assets.load_part(pose.beast, spec.parts.head) {
                let em = assets.load_part(pose.beast, spec.parts.head_emote);
                blit_morph_pair(buf, sz, &calm, em.as_deref(), m_head, sp.roar_amt as f32);
            }
            m_head
        }
        ShanhaijingRigPose::Winged(wp) => {
            let m_body = m_fg.then(Affine2D::translate(0.0, wp.recoil_y as f32));
            if let Some(tail) = assets.load_part(pose.beast, spec.parts.tail) {
                let m_tail = m_body.then(Affine2D::rotate_around(piv.tail.0 as f32, piv.tail.1 as f32, wp.tail_sway as f32));
                let (amp, spd) = (wp.tail_amp as f32, wp.tail_speed as f32);
                let root_y = ((piv.tail.1 as f32) - 0.08).clamp(0.0, 0.80);
                let span_y = (1.0 - root_y).max(0.20);
                if amp > 1e-5 {
                    blit_deformed(buf, sz, &tail, m_tail, amp + 0.025, |lu, lv| {
                        let w = ((lv - root_y) / span_y).clamp(0.0, 1.0).powf(1.35);
                        (lu - (lv * 11.0 - sec * spd).sin() * amp * w, lv - (lv * 9.0 - sec * spd).cos() * amp * 0.35 * w)
                    });
                } else {
                    blit_affine(buf, sz, &tail, m_tail, 1.0);
                }
            }
            for (part, pivot, dir, ang) in [
                (spec.parts.wing_l, piv.wing_l, -1.0_f32, wp.wing_l_angle as f32),
                (spec.parts.wing_r, piv.wing_r, 1.0_f32, wp.wing_r_angle as f32),
            ] {
                if let Some(wing) = assets.load_part(pose.beast, part) {
                    let (px_p, py_p, tip, abs_a) = (pivot.0 as f32, pivot.1 as f32, wp.tip_flex as f32, ang.abs());
                    let m_wing = m_body.then(Affine2D::rotate_around(px_p, py_p, ang));
                    if tip.abs() > 1e-5 || abs_a > 1e-4 {
                        blit_deformed(buf, sz, &wing, m_wing, 0.055, |lu, lv| {
                            let out0 = (((lu - px_p) * dir).max(0.0)) / 0.46;
                            let u1 = px_p + (lu - px_p) / (1.0 - abs_a * 0.12 * out0.min(1.0)).max(0.5);
                            let out1 = (((u1 - px_p) * dir).max(0.0)) / 0.46;
                            let su = px_p + (lu - px_p) / (1.0 - abs_a * 0.12 * out1.min(1.0)).max(0.5);
                            (su, lv - out1.min(1.2).powf(1.6) * tip)
                        });
                    } else {
                        blit_affine(buf, sz, &wing, m_wing, 1.0);
                    }
                }
            }
            let m_head = m_body.then(Affine2D::rotate_around(piv.head.0 as f32, piv.head.1 as f32, wp.body_nod_angle as f32));
            if let Some(calm) = assets.load_part(pose.beast, spec.parts.body) {
                let em = assets.load_part(pose.beast, spec.parts.body_emote);
                blit_morph_pair(buf, sz, &calm, em.as_deref(), m_head, wp.sing_amt as f32);
            }
            m_head
        }
        ShanhaijingRigPose::Quadruped(qp) => {
            let m_torso = m_fg
                .then(Affine2D::translate(0.0, qp.torso_y as f32))
                .then(Affine2D::rotate_around(piv.torso.0 as f32, piv.torso.1 as f32, qp.torso_pitch as f32));
            if let Some(leg_l) = assets.load_part(pose.beast, spec.parts.leg_l) {
                let m = m_torso.then(Affine2D::rotate_around(piv.leg_l.0 as f32, piv.leg_l.1 as f32, qp.leg_l_angle as f32));
                blit_affine(buf, sz, &leg_l, m, 1.0);
            }
            if let Some(torso) = assets.load_part(pose.beast, spec.parts.torso) {
                let flame = qp.flame_intensity as f32;
                if flame > 1e-4 {
                    blit_deformed(buf, sz, &torso, m_torso, 0.02, |lu, lv| {
                        let fm = if lu > 0.72 { ((lu - 0.72) / 0.22).clamp(0.0, 1.0) }
                            else if lu < 0.25 { ((0.25 - lu) / 0.12).clamp(0.0, 1.0) * 0.55 }
                            else { 0.0 };
                        (
                            lu - (sec * 1.6 + lu * 6.5).cos() * 0.0030 * flame * fm,
                            lv - (sec * 2.1 + lu * 8.0).sin() * 0.0055 * flame * fm,
                        )
                    });
                } else {
                    blit_affine(buf, sz, &torso, m_torso, 1.0);
                }
            }
            if let Some(leg_r) = assets.load_part(pose.beast, spec.parts.leg_r) {
                let m = m_torso.then(Affine2D::rotate_around(piv.leg_r.0 as f32, piv.leg_r.1 as f32, qp.leg_r_angle as f32));
                blit_affine(buf, sz, &leg_r, m, 1.0);
            }
            let m_head = m_torso.then(Affine2D::rotate_around(piv.head.0 as f32, piv.head.1 as f32, qp.head_angle as f32));
            if let Some(head) = assets.load_part(pose.beast, spec.parts.head) {
                blit_affine(buf, sz, &head, m_head, 1.0);
            }
            m_head
        }
        ShanhaijingRigPose::Tailed(tp) => {
            let m_body = m_fg
                .then(Affine2D::translate(0.0, tp.body_y as f32))
                .then(Affine2D::scale_around(piv.torso.0 as f32, piv.torso.1 as f32, 1.0, tp.body_sy as f32));
            if let Some(tail) = assets.load_part(pose.beast, spec.parts.tail) {
                let (rx, ry, amp, spd) = (piv.tail.0 as f32, piv.tail.1 as f32, tp.tail_amp as f32, tp.tail_speed as f32);
                let m_tail = m_body.then(Affine2D::rotate_around(rx, ry, tp.tail_sway as f32));
                if amp > 1e-5 {
                    blit_deformed(buf, sz, &tail, m_tail, amp + 0.03, |lu, lv| {
                        let w = ((lu - rx).hypot(lv - ry) / 0.46).clamp(0.0, 1.0).powf(1.35);
                        let ph = lu * 5.0 + lv * 9.5 - sec * spd;
                        (lu - ph.sin() * amp * w, lv - (ph * 0.85).cos() * amp * 0.42 * w)
                    });
                } else {
                    blit_affine(buf, sz, &tail, m_tail, 1.0);
                }
            }
            if let Some(body) = assets.load_part(pose.beast, spec.parts.body) {
                blit_affine(buf, sz, &body, m_body, 1.0);
            }
            let m_head = m_body
                .then(Affine2D::rotate_around(piv.head.0 as f32, piv.head.1 as f32, tp.head_angle as f32))
                .then(Affine2D::translate(0.0, tp.head_y as f32));
            if let Some(head) = assets.load_part(pose.beast, spec.parts.head) {
                blit_affine(buf, sz, &head, m_head, 1.0);
            }
            m_head
        }
    }
}

/// Maximum retained scratch pixels per thread (`256×256` ≈ 1 MiB) so normal avatar renders reuse
/// the premultiplied RGBA buffer with zero heap allocations while rare oversized renders shrink.
const MAX_RETAINED_SCRATCH_PIXELS: usize = 256 * 256;

thread_local! {
    static SCRATCH_RGBA: RefCell<Vec<[f32; 4]>> = const { RefCell::new(Vec::new()) };
}

/// Composites one full-bleed circular《山海经》2.5D avatar frame into an `RgbaImage`.
///
/// Returns `None` if the beast's core `bg.webp` asset is absent on disk so callers can fall back
/// cleanly to legacy assets in isolated headless tests.
pub fn composite_shanhaijing_pose(
    pose: &ShanhaijingFramePose,
    pixel_size: u32,
    saturation: f64,
    assets: &ShanhaijingAssets,
) -> Option<image::RgbaImage> {
    let spec = pose.beast.spec();
    let bg = assets.load_part(pose.beast, Some(spec.parts.bg))?;
    let sz = pixel_size.clamp(8, 1024);
    let sz_f = sz as f32;
    let pixel_count = (sz as usize).saturating_mul(sz as usize);
    let mut out = image::RgbaImage::new(sz, sz);

    let (half, inv_sz) = (sz_f * 0.5, 1.0 / sz_f);
    let r_clip = half - 0.5;
    let lw1 = (2.0_f32).max(sz_f * 0.013);
    let r_rim1 = r_clip - lw1 * 0.5;
    let lw2 = (1.2_f32).max(sz_f * 0.008);
    let r_rim2 = r_clip - 1.0;
    let (foil_cx, foil_cy, foil_alpha) = (pose.foil_center_x as f32, pose.foil_center_y as f32, pose.foil_alpha as f32);
    let (gr, gg, gb) = (
        f32::from(pose.rim_glow_rgb[0]) / 255.0,
        f32::from(pose.rim_glow_rgb[1]) / 255.0,
        f32::from(pose.rim_glow_rgb[2]) / 255.0,
    );
    let rim_a = pose.rim_glow_alpha as f32;
    let (dot_cx, dot_cy, dot_r) = (sz_f * 0.80, sz_f * 0.20, (sz_f * 0.095).max(2.5));
    let dot_halo_r = dot_r + (sz_f * 0.028).max(1.2);

    SCRATCH_RGBA.with(|cell| {
        let mut scratch = cell.borrow_mut();
        scratch.resize(pixel_count, [0.0_f32; 4]);
        scratch[..pixel_count].fill([0.0_f32; 4]);
        let buf = &mut scratch[..pixel_count];

        let bg_xform = Affine2D::translate(pose.bg_offset_x as f32, pose.bg_offset_y as f32)
            .then(Affine2D::scale_around(0.5, 0.5, pose.bg_scale as f32, pose.bg_scale as f32));
        blit_affine(buf, sz, &bg, bg_xform, 1.0);

        let m_fg = Affine2D::translate(pose.fg_offset_x as f32, pose.fg_offset_y as f32);
        let eye_xform = composite_rig_layers(buf, sz, &spec, pose, m_fg, assets);
        paint_live_eyes(buf, sz, &spec, pose, eye_xform);

        if let Some(clouds) = assets.load_layer(SHANHAIJING_CLOUD_ASSET) {
            let m_clouds = Affine2D::translate(pose.cloud_offset_x as f32, pose.cloud_offset_y as f32)
                .then(Affine2D::scale_around(0.5, 0.5, pose.cloud_scale as f32, pose.cloud_scale as f32));
            blit_affine(buf, sz, &clouds, m_clouds, pose.cloud_alpha as f32);
        }

        for py in 0..sz {
            let (dy, v, row) = ((py as f32 + 0.5) - half, (py as f32 + 0.5) * inv_sz, (py as usize) * (sz as usize));
            for px in 0..sz {
                let dx = (px as f32 + 0.5) - half;
                let dist = dx.hypot(dy);
                let circle_cov = (r_clip + 0.5 - dist).clamp(0.0, 1.0);
                if circle_cov <= 1e-4 {
                    continue;
                }
                let p = buf[row + (px as usize)];
                let a = p[3].clamp(0.0, 1.0);
                let (mut r, mut g, mut b) = if a > 1e-5 {
                    ((p[0] / a).clamp(0.0, 1.0), (p[1] / a).clamp(0.0, 1.0), (p[2] / a).clamp(0.0, 1.0))
                } else {
                    (0.08, 0.08, 0.095)
                };

                if foil_alpha > 0.002 {
                    let t = (((px as f32 + 0.5) * inv_sz - (foil_cx - 0.55)) + (v - (foil_cy - 0.55))) / 2.20;
                    let fg_col = sample_sir_foil_gradient(t);
                    let fa = fg_col[3] * foil_alpha;
                    if fa > 1e-4 {
                        r += (color_dodge_ch(r, fg_col[0]) - r) * fa;
                        g += (color_dodge_ch(g, fg_col[1]) - g) * fa;
                        b += (color_dodge_ch(b, fg_col[2]) - b) * fa;
                    }
                }
                let c1 = (lw1 * 0.5 + 0.5 - (dist - r_rim1).abs()).clamp(0.0, 1.0);
                if c1 > 1e-4 {
                    let dir_boost = 0.88 + 0.24 * (-(dx + dy) * 0.707 / r_clip.max(1.0)).clamp(-1.0, 1.0);
                    let sa = (c1 * rim_a * dir_boost).clamp(0.0, 1.0);
                    r += (gr - r) * sa; g += (gg - g) * sa; b += (gb - b) * sa;
                }
                let c2 = (lw2 * 0.5 + 0.5 - (dist - r_rim2).abs()).clamp(0.0, 1.0);
                if c2 > 1e-4 {
                    let sa = c2 * 0.30;
                    r += (1.0 - r) * sa; g += (1.0 - g) * sa; b += (1.0 - b) * sa;
                }
                if pose.notify {
                    let dd = ((px as f32 + 0.5) - dot_cx).hypot((py as f32 + 0.5) - dot_cy);
                    let hc = (dot_halo_r + 0.5 - dd).clamp(0.0, 1.0) * 0.92;
                    if hc > 1e-4 {
                        r += (0.078 - r) * hc; g += (0.078 - g) * hc; b += (0.094 - b) * hc;
                    }
                    let ic = (dot_r + 0.5 - dd).clamp(0.0, 1.0);
                    if ic > 1e-4 {
                        r += (0.141 - r) * ic; g += (0.588 - g) * ic; b += (0.910 - b) * ic;
                    }
                }
                let out_a = (a.max(0.995) * circle_cov).clamp(0.0, 1.0);
                out.put_pixel(px, py, image::Rgba([
                    (r.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8,
                    (g.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8,
                    (b.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8,
                    (out_a * 255.0 + 0.5).floor() as u8,
                ]));
            }
        }

        if scratch.capacity() > MAX_RETAINED_SCRATCH_PIXELS {
            scratch.clear();
            scratch.shrink_to(MAX_RETAINED_SCRATCH_PIXELS);
        }
    });

    let eff_sat = if pose.asleep { saturation.min(0.48) } else { saturation };
    if (eff_sat - 1.0).abs() > 1e-4 { Some(desaturate_rgba_image(&out, eff_sat)) } else { Some(out) }
}

/// Composites a `PlushFrameSample` via the《山海经》engine when its assets are present on disk.
pub fn try_composite_shanhaijing_from_plush(
    sample: &PlushFrameSample,
    pixel_size: u32,
    saturation: f64,
) -> Option<image::RgbaImage> {
    let assets = ShanhaijingAssets::global();
    if !assets.is_available() {
        return None;
    }
    let pose = sample_shanhaijing_pose(&ShanhaijingMotionInput::from_plush_sample(sample, pixel_size));
    composite_shanhaijing_pose(&pose, pixel_size, saturation, assets)
}

/// Composites a live《山海经》frame from explicit motion parameters (`live_avatar.rs` fast path).
pub fn composite_shanhaijing_live(
    input: &ShanhaijingMotionInput,
    pixel_size: u32,
    saturation: f64,
) -> Option<image::RgbaImage> {
    let assets = ShanhaijingAssets::global();
    if !assets.is_available() {
        return None;
    }
    let pose = sample_shanhaijing_pose(input);
    composite_shanhaijing_pose(&pose, pixel_size, saturation, assets)
}

/// Returns true when the bundled《山海经》living avatar assets are present on disk.
pub fn shanhaijing_assets_available() -> bool {
    ShanhaijingAssets::global().is_available()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn affine_inverse_and_sir_gradient_invariants() {
        let m = Affine2D::translate(0.04, -0.02)
            .then(Affine2D::rotate_around(0.46, 0.36, 0.25))
            .then(Affine2D::scale_around(0.5, 0.5, 1.15, 0.92));
        let inv = m.inverse();
        let (tx, ty) = m.apply(0.35, 0.62);
        let (rx, ry) = inv.apply(tx, ty);
        assert!((rx - 0.35).abs() < 1e-4 && (ry - 0.62).abs() < 1e-4);
        assert_eq!(sample_sir_foil_gradient(0.10)[3], 0.0);
        assert!(sample_sir_foil_gradient(0.50)[3] > 0.29);
        assert_eq!(sample_sir_foil_gradient(0.90)[3], 0.0);
    }

    #[test]
    fn scratch_buffer_reuses_allocation_across_composites() {
        if !shanhaijing_assets_available() {
            return;
        }
        let input = ShanhaijingMotionInput::calm(ShanhaijingBeastId::Dragon, 1.25, false);
        let first = composite_shanhaijing_live(&input, 64, 1.0).expect("first composite");
        let (ptr1, cap1) = SCRATCH_RGBA.with(|c| {
            let b = c.borrow();
            (b.as_ptr() as usize, b.capacity())
        });
        assert!(cap1 >= 64 * 64);

        let second = composite_shanhaijing_live(&input, 64, 1.0).expect("second composite");
        let (ptr2, cap2) = SCRATCH_RGBA.with(|c| {
            let b = c.borrow();
            (b.as_ptr() as usize, b.capacity())
        });
        assert_eq!(ptr1, ptr2, "thread-local scratch buffer must reuse heap allocation");
        assert_eq!(cap1, cap2);
        assert_eq!(first.as_raw(), second.as_raw());
    }
}
