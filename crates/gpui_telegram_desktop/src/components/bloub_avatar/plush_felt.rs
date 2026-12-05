//! GPUI & RGBA compositing for Plush/Felt avatars; pure motion, tint, and frame-sampling engine
//! re-exported directly from `fabushi_ui_specs::avatar`.

pub use fabushi_ui_specs::avatar::plush_motion::*;
pub use fabushi_ui_specs::avatar::plush_renderer::*;
pub use fabushi_ui_specs::avatar::plush_tint::*;

use std::collections::{HashMap, VecDeque};
use std::f64::consts::TAU;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use fabushi_ui_specs::contracts::avatar::{
    AvatarHue, AvatarMood, BloubShape, EngineShapeId, PlushState, PlushTransition,
};
use gpui::{ObjectFit, ParentElement, Styled, StyledImage, div, img, px};
use parking_lot::Mutex;

use super::silhouettes::{
    DEMI_VIEWBOX, RAYON, Silhouette, VIEW_BOX, engine_shape_radii, radius_at_angle,
};

pub const EXPECTED_BUNDLED_WEBP_COUNT: usize = 73;
const SHAPE_MORPH_SEC: f64 = 0.45;
const DISSOLVE_EDGE: f64 = 0.12;
const PIXEL_STEP: u32 = 32;
const MAX_TINT_CACHE_ENTRIES: usize = 64;
const MAX_FRAME_CACHE_ENTRIES: usize = 192;

/// Canonical 73 bundled `.webp` plush/felt relative paths under `assets/openbot_plush/`.
pub const BUNDLED_RELATIVE_WEBP_PATHS: [&str; EXPECTED_BUNDLED_WEBP_COUNT] = [
    "bloub/boule.webp",
    "bloub/cloe-corps.webp",
    "bloub/cloe-oeil0-x.webp",
    "bloub/cloe-oeil0-y.webp",
    "bloub/cloe-oeil1-x.webp",
    "bloub/cloe-oeil1-y.webp",
    "bloub/forme-capsule.webp",
    "bloub/forme-carre.webp",
    "bloub/forme-cercle.webp",
    "bloub/forme-fantome.webp",
    "bloub/forme-galet.webp",
    "bloub/forme-goutte.webp",
    "bloub/forme-hexagone.webp",
    "bloub/forme-losange.webp",
    "bloub/forme-meduse.webp",
    "bloub/forme-nuage.webp",
    "bloub/forme-pentagone.webp",
    "bloub/forme-poulpe.webp",
    "bloub/forme-squircle.webp",
    "bloub/forme-triangle.webp",
    "bloub/fred-corps.webp",
    "bloub/fred-oeil0-x.webp",
    "bloub/fred-oeil0-y.webp",
    "bloub/fred-oeil1-x.webp",
    "bloub/fred-oeil1-y.webp",
    "bloub/malu-corps.webp",
    "bloub/malu-oeil0-x.webp",
    "bloub/malu-oeil0-y.webp",
    "bloub/malu-oeil1-x.webp",
    "bloub/malu-oeil1-y.webp",
    "bloub/nexo-corps.webp",
    "bloub/nexo-oeil0-x.webp",
    "bloub/nexo-oeil0-y.webp",
    "bloub/nexo-oeil1-x.webp",
    "bloub/nexo-oeil1-y.webp",
    "bloub/vita-corps.webp",
    "bloub/vita-oeil0-x.webp",
    "bloub/vita-oeil0-y.webp",
    "bloub/vita-oeil1-x.webp",
    "bloub/vita-oeil1-y.webp",
    "bloub/yoshi-corps.webp",
    "bloub/yoshi-oeil0-x.webp",
    "bloub/yoshi-oeil0-y.webp",
    "bloub/yoshi-oeil1-x.webp",
    "bloub/yoshi-oeil1-y.webp",
    "ui/ball-lilac.webp",
    "ui/ball-mint.webp",
    "ui/ball-pink.webp",
    "ui/body-lilac.webp",
    "ui/eye-left.webp",
    "ui/eye-right.webp",
    "ui/felt-pill-amber.webp",
    "ui/felt-pill-lilac.webp",
    "ui/felt-x-ball.webp",
    "ui/fishing-still.webp",
    "ui/server/ambre.webp",
    "ui/server/bleu.webp",
    "ui/server/orange.webp",
    "ui/server/rose.webp",
    "ui/server/rouge.webp",
    "ui/server/turquoise.webp",
    "ui/server/vert.webp",
    "ui/server/violet.webp",
    "ui/server/shape/capsule.webp",
    "ui/server/shape/carre.webp",
    "ui/server/shape/cercle.webp",
    "ui/server/shape/galet.webp",
    "ui/server/shape/hexagone.webp",
    "ui/server/shape/losange.webp",
    "ui/server/shape/nuage.webp",
    "ui/server/shape/pentagone.webp",
    "ui/server/shape/squircle.webp",
    "ui/server/shape/triangle.webp",
];

struct BoundedCache<V> {
    order: VecDeque<String>,
    entries: HashMap<String, V>,
    limit: usize,
}

impl<V: Clone> BoundedCache<V> {
    fn new(limit: usize) -> Self {
        Self {
            order: VecDeque::with_capacity(limit),
            entries: HashMap::with_capacity(limit),
            limit: limit.max(1),
        }
    }

    fn get(&mut self, key: &str) -> Option<V> {
        let value = self.entries.get(key)?.clone();
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.to_owned());
        Some(value)
    }

    fn insert(&mut self, key: String, value: V) {
        let _ = self.insert_returning_evicted(key, value);
    }

    fn insert_returning_evicted(&mut self, key: String, value: V) -> Vec<V> {
        let mut evicted = Vec::new();
        if let Some(pos) = self.order.iter().position(|k| k == &key) {
            self.order.remove(pos);
        }
        if let Some(prev) = self.entries.insert(key.clone(), value) {
            evicted.push(prev);
        }
        self.order.push_back(key);
        while self.entries.len() > self.limit {
            if let Some(oldest) = self.order.pop_front() {
                if let Some(old_val) = self.entries.remove(&oldest) {
                    evicted.push(old_val);
                }
            } else {
                break;
            }
        }
        evicted
    }
}

const MAX_BASE_PLUSH_CACHE_ENTRIES: usize = 128;

/// Resolves and caches the 73 bundled `.webp` plush/felt assets (`+ fishing.webm`).
pub struct BundledPlushAssets {
    root_dir: PathBuf,
    decoded_rgba: Mutex<BoundedCache<Arc<image::RgbaImage>>>,
    untinted_render: Mutex<BoundedCache<Arc<gpui::RenderImage>>>,
    tinted_rgba_cache: Mutex<BoundedCache<Arc<image::RgbaImage>>>,
    tinted_render_cache: Mutex<BoundedCache<Arc<gpui::RenderImage>>>,
}

impl Default for BundledPlushAssets {
    fn default() -> Self {
        Self::new()
    }
}

impl BundledPlushAssets {
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<BundledPlushAssets> = OnceLock::new();
        GLOBAL.get_or_init(Self::new)
    }

    pub fn new() -> Self {
        Self::with_root(Self::discover_root_dir())
    }

    pub fn with_root(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
            decoded_rgba: Mutex::new(BoundedCache::new(MAX_BASE_PLUSH_CACHE_ENTRIES)),
            untinted_render: Mutex::new(BoundedCache::new(MAX_BASE_PLUSH_CACHE_ENTRIES)),
            tinted_rgba_cache: Mutex::new(BoundedCache::new(MAX_TINT_CACHE_ENTRIES)),
            tinted_render_cache: Mutex::new(BoundedCache::new(MAX_TINT_CACHE_ENTRIES)),
        }
    }

    fn discover_root_dir() -> PathBuf {
        let manifest_candidate =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/openbot_plush");
        if manifest_candidate.is_dir() {
            return manifest_candidate;
        }
        if let Ok(cwd) = std::env::current_dir() {
            for rel in [
                "crates/gpui_telegram_desktop/assets/openbot_plush",
                "assets/openbot_plush",
            ] {
                let candidate = cwd.join(rel);
                if candidate.is_dir() {
                    return candidate;
                }
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                let bundle = parent.join("../Resources/assets/openbot_plush");
                if bundle.is_dir() {
                    return bundle;
                }
            }
        }
        manifest_candidate
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub const fn bundled_relative_webp_paths() -> &'static [&'static str] {
        &BUNDLED_RELATIVE_WEBP_PATHS
    }

    pub fn bundled_webp_paths(&self) -> Vec<PathBuf> {
        let mut out = Vec::with_capacity(EXPECTED_BUNDLED_WEBP_COUNT);
        Self::collect_webp_recursive(&self.root_dir, &mut out);
        out.sort();
        out
    }

    fn collect_webp_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                Self::collect_webp_recursive(&path, out);
            } else if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("webp"))
            {
                out.push(path);
            }
        }
    }

    fn normalize_key(rel_path: &str) -> Option<String> {
        let trimmed = rel_path.trim().trim_start_matches('/');
        let stripped = trimmed
            .strip_prefix("assets/openbot_plush/")
            .or_else(|| trimmed.strip_prefix("openbot_plush/"))
            .unwrap_or(trimmed);
        if stripped.is_empty() || stripped.contains("..") || stripped.contains('\\') {
            return None;
        }
        Some(stripped.to_owned())
    }

    pub fn resolve_asset_path(&self, rel_path: &str) -> Option<PathBuf> {
        let key = Self::normalize_key(rel_path)?;
        let direct = self.root_dir.join(&key);
        if direct.is_file() {
            return Some(direct);
        }
        if !key.contains('/') {
            for prefix in ["bloub", "ui", "ui/server", "ui/server/shape"] {
                let candidate = self.root_dir.join(prefix).join(&key);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    pub fn read_bytes(&self, rel_path: &str) -> Result<Vec<u8>, String> {
        let path = self
            .resolve_asset_path(rel_path)
            .ok_or_else(|| format!("plush asset not found: {rel_path}"))?;
        std::fs::read(&path).map_err(|err| format!("failed reading {}: {err}", path.display()))
    }

    pub fn decode_rgba(&self, rel_path: &str) -> Result<Arc<image::RgbaImage>, String> {
        let path = self
            .resolve_asset_path(rel_path)
            .ok_or_else(|| format!("plush asset not found: {rel_path}"))?;
        let canonical_key = path.to_string_lossy().into_owned();
        if let Some(cached) = self.decoded_rgba.lock().get(&canonical_key) {
            return Ok(cached);
        }
        let bytes = std::fs::read(&path)
            .map_err(|err| format!("failed reading {}: {err}", path.display()))?;
        let decoded = image::load_from_memory(&bytes)
            .map_err(|err| format!("failed decoding {}: {err}", path.display()))?
            .into_rgba8();
        let arc = Arc::new(decoded);
        self.decoded_rgba.lock().insert(canonical_key, arc.clone());
        Ok(arc)
    }

    pub fn render_image(&self, rel_path: &str) -> Result<Arc<gpui::RenderImage>, String> {
        let path = self
            .resolve_asset_path(rel_path)
            .ok_or_else(|| format!("plush asset not found: {rel_path}"))?;
        let canonical_key = path.to_string_lossy().into_owned();
        if let Some(cached) = self.untinted_render.lock().get(&canonical_key) {
            return Ok(cached);
        }
        let rgba = self.decode_rgba(rel_path)?;
        let render_img = rgba_to_gpui_render_image((*rgba).clone());
        let evicted = self
            .untinted_render
            .lock()
            .insert_returning_evicted(canonical_key, render_img.clone());
        crate::ui::enqueue_evicted_render_images(evicted);
        Ok(render_img)
    }

    pub fn tinted_rgba(
        &self,
        rel_path: &str,
        hex: &str,
        target_px: Option<u32>,
    ) -> Result<Arc<image::RgbaImage>, String> {
        let resolved_hex = resolve_ink_hex(hex);
        let px_tag = target_px.unwrap_or(0);
        let cache_key = format!("{rel_path}|{resolved_hex}|{px_tag}");
        if let Some(cached) = self.tinted_rgba_cache.lock().get(&cache_key) {
            return Ok(cached);
        }
        let base = self.decode_rgba(rel_path)?;
        let working = match target_px {
            Some(sz) if sz > 0 && (sz != base.width() || sz != base.height()) => {
                image::imageops::resize(&*base, sz, sz, image::imageops::FilterType::Triangle)
            }
            _ => (*base).clone(),
        };
        let tinted = Arc::new(tint_rgba_image(&working, &resolved_hex));
        self.tinted_rgba_cache
            .lock()
            .insert(cache_key, tinted.clone());
        Ok(tinted)
    }

    pub fn decode_rgba_resized(
        &self,
        rel_path: &str,
        target_px: u32,
    ) -> Result<Arc<image::RgbaImage>, String> {
        let base = self.decode_rgba(rel_path)?;
        if target_px == 0 || (base.width() == target_px && base.height() == target_px) {
            return Ok(base);
        }
        let cache_key = format!("{rel_path}|__raw__|{target_px}");
        if let Some(cached) = self.tinted_rgba_cache.lock().get(&cache_key) {
            return Ok(cached);
        }
        let resized = Arc::new(image::imageops::resize(
            &*base,
            target_px,
            target_px,
            image::imageops::FilterType::Triangle,
        ));
        self.tinted_rgba_cache
            .lock()
            .insert(cache_key, resized.clone());
        Ok(resized)
    }

    pub fn tinted_render_image(
        &self,
        rel_path: &str,
        hex: &str,
        target_px: Option<u32>,
    ) -> Result<Arc<gpui::RenderImage>, String> {
        let resolved_hex = resolve_ink_hex(hex);
        let px_tag = target_px.unwrap_or(0);
        let cache_key = format!("{rel_path}|{resolved_hex}|{px_tag}");
        if let Some(cached) = self.tinted_render_cache.lock().get(&cache_key) {
            return Ok(cached);
        }
        let tinted = self.tinted_rgba(rel_path, &resolved_hex, target_px)?;
        let render_img = rgba_to_gpui_render_image((*tinted).clone());
        let evicted = self
            .tinted_render_cache
            .lock()
            .insert_returning_evicted(cache_key, render_img.clone());
        crate::ui::enqueue_evicted_render_images(evicted);
        Ok(render_img)
    }

    pub const fn shape_body_asset(shape: EngineShapeId) -> &'static str {
        match shape {
            EngineShapeId::Cercle => "bloub/forme-cercle.webp",
            EngineShapeId::Galet => "bloub/forme-galet.webp",
            EngineShapeId::Squircle => "bloub/forme-squircle.webp",
            EngineShapeId::Capsule => "bloub/forme-capsule.webp",
            EngineShapeId::Triangle => "bloub/forme-triangle.webp",
            EngineShapeId::Hexagone => "bloub/forme-hexagone.webp",
            EngineShapeId::Nuage => "bloub/forme-nuage.webp",
            EngineShapeId::Goutte => "bloub/forme-goutte.webp",
            EngineShapeId::Carre => "bloub/forme-carre.webp",
            EngineShapeId::Losange => "bloub/forme-losange.webp",
            EngineShapeId::Pentagone => "bloub/forme-pentagone.webp",
            EngineShapeId::Fantome => "bloub/forme-fantome.webp",
            EngineShapeId::Meduse => "bloub/forme-meduse.webp",
            EngineShapeId::Poulpe => "bloub/forme-poulpe.webp",
        }
    }
}

#[inline]
pub fn tint_rgba_image(src: &image::RgbaImage, hex: &str) -> image::RgbaImage {
    let ramp = tint_ramp(hex);
    let mut out = src.clone();
    for px in out.chunks_exact_mut(4) {
        let entry = ramp[px[0] as usize];
        px[0] = entry[0];
        px[1] = entry[1];
        px[2] = entry[2];
    }
    out
}

/// Rec.709 desaturation color matrix (`plush-draw.ts:L219-L243`).
pub fn saturation_matrix(s: f64) -> [f64; 20] {
    let sat = if s.is_finite() {
        s.clamp(0.0, 2.0)
    } else {
        1.0
    };
    [
        0.213 + 0.787 * sat,
        0.715 - 0.715 * sat,
        0.072 - 0.072 * sat,
        0.0,
        0.0,
        0.213 - 0.213 * sat,
        0.715 + 0.285 * sat,
        0.072 - 0.072 * sat,
        0.0,
        0.0,
        0.213 - 0.213 * sat,
        0.715 - 0.715 * sat,
        0.072 + 0.928 * sat,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
    ]
}

pub fn desaturate_rgba_image(src: &image::RgbaImage, saturation: f64) -> image::RgbaImage {
    let m = saturation_matrix(saturation);
    let mut out = src.clone();
    for px in out.chunks_exact_mut(4) {
        let r = f64::from(px[0]);
        let g = f64::from(px[1]);
        let b = f64::from(px[2]);
        px[0] = (m[0] * r + m[1] * g + m[2] * b + 0.5)
            .floor()
            .clamp(0.0, 255.0) as u8;
        px[1] = (m[5] * r + m[6] * g + m[7] * b + 0.5)
            .floor()
            .clamp(0.0, 255.0) as u8;
        px[2] = (m[10] * r + m[11] * g + m[12] * b + 0.5)
            .floor()
            .clamp(0.0, 255.0) as u8;
    }
    out
}

/// Converts RGBA8 into GPUI's BGRA8 [`gpui::RenderImage`] (`pixel.swap(0, 2)`).
pub fn rgba_to_gpui_render_image(mut rgba: image::RgbaImage) -> Arc<gpui::RenderImage> {
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let frame = image::Frame::new(rgba);
    Arc::new(gpui::RenderImage::new(vec![frame]))
}

pub fn plush_pixels(size_px: f32, scale_factor: f32) -> u32 {
    let safe_size = if size_px.is_finite() {
        size_px.clamp(1.0, 1024.0)
    } else {
        PIXEL_STEP as f32
    };
    let safe_scale = if scale_factor.is_finite() {
        scale_factor.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let scaled = (f64::from(safe_size) * f64::from(safe_scale))
        .ceil()
        .clamp(1.0, 1024.0) as u32;
    let stepped = scaled.div_ceil(PIXEL_STEP).saturating_mul(PIXEL_STEP);
    stepped.clamp(PIXEL_STEP, 1024)
}

#[inline]
fn clamp01(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

#[inline]
fn ease_out_quint(t: f64) -> f64 {
    1.0 - (1.0 - clamp01(t)).powi(5)
}

fn sample_rgba_premul_bilinear(img: &image::RgbaImage, u: f64, v: f64) -> [f64; 4] {
    let w = img.width();
    let h = img.height();
    if w == 0 || h == 0 {
        return [0.0; 4];
    }
    let fx = (u.clamp(0.0, 1.0) * f64::from(w) - 0.5).clamp(0.0, f64::from(w - 1));
    let fy = (v.clamp(0.0, 1.0) * f64::from(h) - 0.5).clamp(0.0, f64::from(h - 1));
    let x0 = fx.floor() as u32;
    let y0 = fy.floor() as u32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = fx - f64::from(x0);
    let ty = fy - f64::from(y0);
    let fetch = |x: u32, y: u32| -> [f64; 4] {
        let p = img.get_pixel(x, y).0;
        let a = f64::from(p[3]) / 255.0;
        [
            (f64::from(p[0]) / 255.0) * a,
            (f64::from(p[1]) / 255.0) * a,
            (f64::from(p[2]) / 255.0) * a,
            a,
        ]
    };
    let c00 = fetch(x0, y0);
    let c10 = fetch(x1, y0);
    let c01 = fetch(x0, y1);
    let c11 = fetch(x1, y1);
    let mut out = [0.0; 4];
    for i in 0..4 {
        let top = c00[i] + (c10[i] - c00[i]) * tx;
        let bot = c01[i] + (c11[i] - c01[i]) * tx;
        out[i] = top + (bot - top) * ty;
    }
    out
}

#[inline]
fn premul_to_rgba8(p: [f64; 4]) -> [u8; 4] {
    let a = p[3].clamp(0.0, 1.0);
    if a <= 1e-6 {
        return [0, 0, 0, 0];
    }
    [
        ((p[0] / a).clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8,
        ((p[1] / a).clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8,
        ((p[2] / a).clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8,
        (a * 255.0 + 0.5).floor() as u8,
    ]
}

/// 64-ray radial `Warp` body interpolator (`plush.js:L276-L333`).
pub fn warp_blend_bodies(
    avant: &image::RgbaImage,
    apres: &image::RgbaImage,
    ra: &[f64; 64],
    rb: &[f64; 64],
    elapsed_sec: f64,
    out_size: u32,
) -> image::RgbaImage {
    let sz = out_size.max(1);
    let melange = ease_out_quint(clamp01(elapsed_sec / SHAPE_MORPH_SEC));
    let rc: [f64; 64] = std::array::from_fn(|i| lerp(ra[i], rb[i], melange));
    let mut out = image::RgbaImage::new(sz, sz);
    let inv = 1.0 / f64::from(sz);
    for py in 0..sz {
        let qy = (f64::from(py) + 0.5) * inv * 2.0 - 1.0;
        for px in 0..sz {
            let qx = (f64::from(px) + 0.5) * inv * 2.0 - 1.0;
            let ang = qy.atan2(qx);
            let r_cur = radius_at_angle(&rc, ang).max(1e-6);
            let scale_a = radius_at_angle(ra, ang) / r_cur;
            let scale_b = radius_at_angle(rb, ang) / r_cur;
            let pa = sample_rgba_premul_bilinear(
                avant,
                (qx * scale_a + 1.0) * 0.5,
                (qy * scale_a + 1.0) * 0.5,
            );
            let pb = sample_rgba_premul_bilinear(
                apres,
                (qx * scale_b + 1.0) * 0.5,
                (qy * scale_b + 1.0) * 0.5,
            );
            let mixed = [
                lerp(pa[0], pb[0], melange),
                lerp(pa[1], pb[1], melange),
                lerp(pa[2], pb[2], melange),
                lerp(pa[3], pb[3], melange),
            ];
            out.put_pixel(px, py, image::Rgba(premul_to_rgba8(mixed)));
        }
    }
    out
}

fn grad_noise_2d(x: f64, y: f64, seed: u32) -> f64 {
    let xi = x.floor() as i32;
    let yi = y.floor() as i32;
    let xf = x - f64::from(xi);
    let yf = y - f64::from(yi);
    let fade = |t: f64| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let grad = |ix: i32, iy: i32| -> (f64, f64) {
        let mut h = ((ix as u32)
            .wrapping_mul(0x27d4_eb2d)
            .wrapping_add((iy as u32).wrapping_mul(0x1656_67b1)))
            ^ seed.wrapping_mul(0x9e37_79b9);
        h = (h ^ (h >> 15)).wrapping_mul(0x85eb_ca6b);
        let ang = (f64::from(h & 0xffff) / 65536.0) * TAU;
        (ang.cos(), ang.sin())
    };
    let dot_corner = |cx: i32, cy: i32| {
        let (gx, gy) = grad(cx, cy);
        gx * (x - f64::from(cx)) + gy * (y - f64::from(cy))
    };
    let u = fade(xf);
    let v = fade(yf);
    let nx0 = lerp(dot_corner(xi, yi), dot_corner(xi + 1, yi), u);
    let nx1 = lerp(dot_corner(xi, yi + 1), dot_corner(xi + 1, yi + 1), u);
    lerp(nx0, nx1, v)
}

fn fractal_noise_4oct_seed7(vb_x: f64, vb_y: f64) -> f64 {
    let mut sum = 0.0;
    let mut amp = 0.5;
    let mut freq = 0.05;
    for oct in 0..4_u32 {
        sum += amp * grad_noise_2d(vb_x * freq, vb_y * freq, 7_u32.wrapping_add(oct * 31));
        freq *= 2.0;
        amp *= 0.5;
    }
    (sum * 0.28 + 0.505).clamp(0.31, 0.70)
}

/// Deterministic 4-octave fractal-noise `Dissolve` wipe (`De = 0.12`, `plush.js:L412-L447`).
pub fn dissolve_blend_bodies(
    avant: &image::RgbaImage,
    apres: &image::RgbaImage,
    melange: f64,
    out_size: u32,
) -> image::RgbaImage {
    let sz = out_size.max(1);
    let slope = 1.0 / (0.4 * DISSOLVE_EDGE); // 20.833333333333332
    let intercept = (clamp01(melange) * 1.12 + 0.75) / DISSOLVE_EDGE;
    let mut out = image::RgbaImage::new(sz, sz);
    let inv = 1.0 / f64::from(sz);
    for py in 0..sz {
        let v = (f64::from(py) + 0.5) * inv;
        let vb_y = v * VIEW_BOX - DEMI_VIEWBOX;
        for px in 0..sz {
            let u = (f64::from(px) + 0.5) * inv;
            let vb_x = u * VIEW_BOX - DEMI_VIEWBOX;
            let n = fractal_noise_4oct_seed7(vb_x, vb_y);
            let wa = clamp01(slope * n + (1.0 - intercept));
            let wb = clamp01(-slope * n + intercept);
            let pa = sample_rgba_premul_bilinear(avant, u, v);
            let pb = sample_rgba_premul_bilinear(apres, u, v);
            let mut acc = [pa[0] * wa, pa[1] * wa, pa[2] * wa, pa[3] * wa];
            let sb = [pb[0] * wb, pb[1] * wb, pb[2] * wb, pb[3] * wb];
            let inv_sb = 1.0 - sb[3];
            for c in 0..4 {
                acc[c] = sb[c] + acc[c] * inv_sb;
            }
            out.put_pixel(px, py, image::Rgba(premul_to_rgba8(acc)));
        }
    }
    out
}

#[inline]
fn mul_affine(m1: &[f64; 6], m2: &[f64; 6]) -> [f64; 6] {
    [
        m1[0] * m2[0] + m1[2] * m2[1],
        m1[1] * m2[0] + m1[3] * m2[1],
        m1[0] * m2[2] + m1[2] * m2[3],
        m1[1] * m2[2] + m1[3] * m2[3],
        m1[0] * m2[4] + m1[2] * m2[5] + m1[4],
        m1[1] * m2[4] + m1[3] * m2[5] + m1[5],
    ]
}

#[inline]
fn invert_affine(m: &[f64; 6]) -> Option<[f64; 6]> {
    let det = m[0] * m[3] - m[1] * m[2];
    if det.abs() <= 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let ia = m[3] * inv;
    let ib = -m[1] * inv;
    let ic = -m[2] * inv;
    let id = m[0] * inv;
    Some([
        ia,
        ib,
        ic,
        id,
        -(ia * m[4] + ic * m[5]),
        -(ib * m[4] + id * m[5]),
    ])
}

#[inline]
fn apply_affine(m: &[f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

#[inline]
fn blend_over_premul(dst: &mut [f64; 4], src: [f64; 4]) {
    let inv_a = (1.0 - src[3]).clamp(0.0, 1.0);
    for i in 0..4 {
        dst[i] = (src[i] + dst[i] * inv_a).clamp(0.0, 1.0);
    }
}

#[inline]
fn rrect_inside(lx: f64, ly: f64, half_w: f64, half_h: f64, r: f64) -> f64 {
    let rr = r.min(half_w).min(half_h).max(0.0);
    let qx = lx.abs() - (half_w - rr);
    let qy = ly.abs() - (half_h - rr);
    let dist = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rr;
    clamp01(0.5 - dist)
}

fn sample_pieces_isolated_plus_lighter(
    lx: f64,
    ly: f64,
    pieces: &[PlushPiece],
    tex_x: &image::RgbaImage,
    tex_y: &image::RgbaImage,
) -> [f64; 4] {
    let additive = pieces.len() > 1;
    let mut acc = [0.0_f64; 4];
    for piece in pieces {
        if piece.w <= 1e-9 || piece.h <= 1e-9 {
            continue;
        }
        if lx < piece.x || lx > piece.x + piece.w || ly < piece.y || ly > piece.y + piece.h {
            continue;
        }
        let u = piece.sx + ((lx - piece.x) / piece.w) * piece.sw;
        let v = piece.sy + ((ly - piece.y) / piece.h) * piece.sh;
        let tex = match piece.src {
            PadAxis::X => tex_x,
            PadAxis::Y => tex_y,
        };
        let s = sample_rgba_premul_bilinear(tex, u, v);
        if additive {
            for c in 0..4 {
                acc[c] = (acc[c] + s[c]).min(1.0);
            }
        } else {
            blend_over_premul(&mut acc, s);
        }
    }
    acc
}

fn rasterize_round_polyline(
    buf: &mut [[f64; 4]],
    sz: u32,
    pts_px: &[(f64, f64)],
    stroke_px: f64,
    rgb8: [u8; 3],
    opacity: f64,
) {
    if pts_px.len() < 2 || opacity <= 0.001 || stroke_px <= 0.01 {
        return;
    }
    let radius = stroke_px * 0.5;
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(x, y) in pts_px {
        min_x = min_x.min(x - radius - 1.5);
        max_x = max_x.max(x + radius + 1.5);
        min_y = min_y.min(y - radius - 1.5);
        max_y = max_y.max(y + radius + 1.5);
    }
    let x0 = min_x.floor().max(0.0) as u32;
    let x1 = max_x.ceil().min(f64::from(sz)) as u32;
    let y0 = min_y.floor().max(0.0) as u32;
    let y1 = max_y.ceil().min(f64::from(sz)) as u32;
    let cr = f64::from(rgb8[0]) / 255.0;
    let cg = f64::from(rgb8[1]) / 255.0;
    let cb = f64::from(rgb8[2]) / 255.0;
    for py in y0..y1 {
        let cy = f64::from(py) + 0.5;
        for px in x0..x1 {
            let cx = f64::from(px) + 0.5;
            let mut min_dist = f64::INFINITY;
            for seg in pts_px.windows(2) {
                let (ax, ay) = seg[0];
                let (bx, by) = seg[1];
                let dx = bx - ax;
                let dy = by - ay;
                let len_sq = dx * dx + dy * dy;
                let t = if len_sq <= 1e-9 {
                    0.0
                } else {
                    ((cx - ax) * dx + (cy - ay) * dy) / len_sq
                }
                .clamp(0.0, 1.0);
                let proj_x = ax + t * dx;
                let proj_y = ay + t * dy;
                min_dist = min_dist.min((cx - proj_x).hypot(cy - proj_y));
            }
            let cov = clamp01(radius + 0.5 - min_dist) * clamp01(opacity);
            if cov > 1e-4 {
                let idx = (py * sz + px) as usize;
                blend_over_premul(&mut buf[idx], [cr * cov, cg * cov, cb * cov, cov]);
            }
        }
    }
}

fn load_body_rgba(
    assets: &BundledPlushAssets,
    rel_path: &str,
    tint_hex: Option<&str>,
    target_px: Option<u32>,
) -> Option<Arc<image::RgbaImage>> {
    match tint_hex {
        Some(hex) => assets.tinted_rgba(rel_path, hex, target_px).ok(),
        None => match target_px {
            Some(sz) if sz > 0 => assets.decode_rgba_resized(rel_path, sz).ok(),
            _ => assets.decode_rgba(rel_path).ok(),
        },
    }
}

fn blit_viewbox_sprite(
    buf: &mut [[f64; 4]],
    sz: u32,
    px_per_vb: f64,
    sprite: &image::RgbaImage,
    vb_x: f64,
    vb_y: f64,
    vb_w: f64,
    vb_h: f64,
    opacity: f64,
) {
    if vb_w <= 1e-6 || vb_h <= 1e-6 || opacity <= 0.001 {
        return;
    }
    let half_px = f64::from(sz) * 0.5;
    let x0_f = half_px + vb_x * px_per_vb;
    let y0_f = half_px + vb_y * px_per_vb;
    let w_f = vb_w * px_per_vb;
    let h_f = vb_h * px_per_vb;
    let x0 = x0_f.floor().max(0.0) as u32;
    let y0 = y0_f.floor().max(0.0) as u32;
    let x1 = (x0_f + w_f).ceil().min(f64::from(sz)) as u32;
    let y1 = (y0_f + h_f).ceil().min(f64::from(sz)) as u32;
    let op = clamp01(opacity);
    for py in y0..y1 {
        let vy = (f64::from(py) + 0.5 - y0_f) / h_f.max(1e-6);
        if !(0.0..=1.0).contains(&vy) {
            continue;
        }
        for px in x0..x1 {
            let ux = (f64::from(px) + 0.5 - x0_f) / w_f.max(1e-6);
            if !(0.0..=1.0).contains(&ux) {
                continue;
            }
            let mut s = sample_rgba_premul_bilinear(sprite, ux, vy);
            for ch in &mut s {
                *ch *= op;
            }
            blend_over_premul(&mut buf[(py * sz + px) as usize], s);
        }
    }
}

/// CPU RGBA8 compositor for `PlushFrameSample` with isolated `plus-lighter` 9-slice pads and 4-band `lid_mask`.
pub fn composite_plush_rgba_with_assets(
    sample: &PlushFrameSample,
    pixel_size: u32,
    saturation: f64,
    assets: &BundledPlushAssets,
) -> image::RgbaImage {
    let sz = pixel_size.clamp(8, 1024);
    let px_per_vb = f64::from(sz) / VIEW_BOX;
    let half_px = f64::from(sz) * 0.5;
    let mut buf = vec![[0.0_f64; 4]; (sz as usize).saturating_mul(sz as usize)];

    let body_sx = sample.transition_sample.sx;
    let body_sy = sample.transition_sample.sy * sample.breath_sy;
    let body_alpha = clamp01(sample.body_alpha);

    if body_alpha > 0.001 && body_sx.abs() > 1e-4 && body_sy.abs() > 1e-4 {
        let blended_body: Option<Arc<image::RgbaImage>> = match sample.transition_sample.corps {
            TransitionBodyStage::Avant => load_body_rgba(
                assets,
                &sample.avant_body_asset,
                sample.avant_ink_hex.as_deref(),
                Some(sz),
            )
            .or_else(|| {
                load_body_rgba(
                    assets,
                    &sample.apres_body_asset,
                    sample.apres_ink_hex.as_deref(),
                    Some(sz),
                )
            }),
            TransitionBodyStage::Apres => load_body_rgba(
                assets,
                &sample.apres_body_asset,
                sample.apres_ink_hex.as_deref(),
                Some(sz),
            )
            .or_else(|| {
                load_body_rgba(
                    assets,
                    &sample.avant_body_asset,
                    sample.avant_ink_hex.as_deref(),
                    Some(sz),
                )
            }),
            TransitionBodyStage::Deux => {
                let avant_img = load_body_rgba(
                    assets,
                    &sample.avant_body_asset,
                    sample.avant_ink_hex.as_deref(),
                    Some(sz),
                );
                let apres_img = load_body_rgba(
                    assets,
                    &sample.apres_body_asset,
                    sample.apres_ink_hex.as_deref(),
                    Some(sz),
                );
                match (avant_img, apres_img) {
                    (Some(av), Some(ap)) if sample.transition == PlushTransition::Warp => {
                        Some(Arc::new(warp_blend_bodies(
                            &av,
                            &ap,
                            &sample.avant_radii,
                            &sample.apres_radii,
                            sample.transition_elapsed_sec,
                            sz,
                        )))
                    }
                    (Some(av), Some(ap)) if sample.transition == PlushTransition::Dissolve => {
                        Some(Arc::new(dissolve_blend_bodies(
                            &av,
                            &ap,
                            sample.transition_sample.melange,
                            sz,
                        )))
                    }
                    (_, ap) => ap,
                }
            }
        };
        if let Some(body_tex) = blended_body {
            let unit_scale = (body_sx - 1.0).abs() < 1e-4 && (body_sy - 1.0).abs() < 1e-4;
            if unit_scale && body_tex.width() == sz && body_tex.height() == sz {
                let raw = body_tex.as_raw();
                let inv_255 = 1.0 / 255.0;
                for (dst, px) in buf.iter_mut().zip(raw.chunks_exact(4)) {
                    let a = f64::from(px[3]) * inv_255;
                    if a <= 1e-6 {
                        continue;
                    }
                    let scale = a * body_alpha;
                    *dst = [
                        f64::from(px[0]) * inv_255 * scale,
                        f64::from(px[1]) * inv_255 * scale,
                        f64::from(px[2]) * inv_255 * scale,
                        scale,
                    ];
                }
            } else {
                for py in 0..sz {
                    let vb_y = ((f64::from(py) + 0.5 - half_px) / px_per_vb) / body_sy;
                    let v = (vb_y + DEMI_VIEWBOX) / VIEW_BOX;
                    if !(0.0..=1.0).contains(&v) {
                        continue;
                    }
                    for px in 0..sz {
                        let vb_x = ((f64::from(px) + 0.5 - half_px) / px_per_vb) / body_sx;
                        let u = (vb_x + DEMI_VIEWBOX) / VIEW_BOX;
                        if !(0.0..=1.0).contains(&u) {
                            continue;
                        }
                        let mut p = sample_rgba_premul_bilinear(&body_tex, u, v);
                        for ch in &mut p {
                            *ch *= body_alpha;
                        }
                        buf[(py * sz + px) as usize] = p;
                    }
                }
            }
        } else {
            // Procedural felt-silhouette fallback when bundled `.webp` assets are absent on disk.
            let radii = match sample.transition_sample.corps {
                TransitionBodyStage::Avant => &sample.avant_radii,
                TransitionBodyStage::Apres | TransitionBodyStage::Deux => &sample.apres_radii,
            };
            let lut = tint_ramp(&sample.ink_hex);
            let aa_vb = (1.2 / px_per_vb).max(0.75);
            for py in 0..sz {
                let vb_y = ((f64::from(py) + 0.5 - half_px) / px_per_vb) / body_sy;
                for px in 0..sz {
                    let vb_x = ((f64::from(px) + 0.5 - half_px) / px_per_vb) / body_sx;
                    let dist = vb_x.hypot(vb_y);
                    let ang = vb_y.atan2(vb_x);
                    let r_max = radius_at_angle(radii, ang).max(1.0);
                    let cov = clamp01((r_max - dist) / aa_vb + 0.5) * body_alpha;
                    if cov <= 1e-4 {
                        continue;
                    }
                    let nx = vb_x / RAYON;
                    let ny = vb_y / RAYON;
                    let radial = (dist / r_max).clamp(0.0, 1.0);
                    let light = clamp01(0.76 - 0.34 * radial - 0.14 * ny - 0.08 * nx);
                    let shade = lut[(light * 255.0).round().clamp(0.0, 255.0) as usize];
                    let cr = f64::from(shade[0]) / 255.0;
                    let cg = f64::from(shade[1]) / 255.0;
                    let cb = f64::from(shade[2]) / 255.0;
                    buf[(py * sz + px) as usize] = [cr * cov, cg * cov, cb * cov, cov];
                }
            }
        }

        let vp_body = [
            px_per_vb * body_sx,
            0.0,
            0.0,
            px_per_vb * body_sy,
            half_px,
            half_px,
        ];
        for eye in &sample.eyes {
            paint_plush_eye_layer(
                &mut buf,
                sz,
                &vp_body,
                eye,
                sample.eye_scale,
                body_alpha,
                assets,
            );
        }
    }

    if !sample.busy_dots.is_empty() {
        if let Ok(dot_tex) = assets.tinted_rgba("bloub/boule.webp", &sample.ink_hex, None) {
            for dot in &sample.busy_dots {
                blit_viewbox_sprite(
                    &mut buf,
                    sz,
                    px_per_vb,
                    &dot_tex,
                    dot.x,
                    dot.y,
                    dot.size,
                    dot.size,
                    dot.opacity,
                );
            }
        }
    }
    if let Some(notif) = sample.notif_ball {
        if let Ok(notif_tex) = assets.tinted_rgba("bloub/boule.webp", NOTIFY_COLOR, None) {
            blit_viewbox_sprite(
                &mut buf,
                sz,
                px_per_vb,
                &notif_tex,
                notif.x,
                notif.y,
                notif.size,
                notif.size,
                notif.opacity,
            );
        }
    }
    if !sample.sleep_zs.is_empty() {
        let ink_rgb = parse_hex_rgb(&sample.ink_hex);
        for z in &sample.sleep_zs {
            let pts = [
                (
                    half_px + (z.x - z.half) * px_per_vb,
                    half_px + (z.y - z.half) * px_per_vb,
                ),
                (
                    half_px + (z.x + z.half) * px_per_vb,
                    half_px + (z.y - z.half) * px_per_vb,
                ),
                (
                    half_px + (z.x - z.half) * px_per_vb,
                    half_px + (z.y + z.half) * px_per_vb,
                ),
                (
                    half_px + (z.x + z.half) * px_per_vb,
                    half_px + (z.y + z.half) * px_per_vb,
                ),
            ];
            rasterize_round_polyline(&mut buf, sz, &pts, z.width * px_per_vb, ink_rgb, z.opacity);
        }
    }

    let mut out = image::RgbaImage::new(sz, sz);
    for (idx, &p) in buf.iter().enumerate() {
        let px = (idx as u32) % sz;
        let py = (idx as u32) / sz;
        out.put_pixel(px, py, image::Rgba(premul_to_rgba8(p)));
    }
    if (saturation - 1.0).abs() > 1e-4 {
        desaturate_rgba_image(&out, saturation)
    } else {
        out
    }
}

fn paint_plush_eye_layer(
    buf: &mut [[f64; 4]],
    sz: u32,
    vp_body: &[f64; 6],
    eye: &PlushEyeLayer,
    eye_scale: f64,
    body_alpha: f64,
    assets: &BundledPlushAssets,
) {
    if eye.transform.culled || eye.transform.alpha <= 0.001 {
        return;
    }
    let trans_mat = [1.0, 0.0, 0.0, 1.0, eye.translate_x, eye.translate_y];
    let scale_mat = [eye_scale, 0.0, 0.0, eye_scale, 0.0, 0.0];
    let c_mat = mul_affine(&mul_affine(&trans_mat, &eye.transform.matrix), &scale_mat);
    let m_pad_vb = match eye.inner_unsquash {
        Some(inner) => mul_affine(&c_mat, &inner),
        None => c_mat,
    };
    let t_pad = mul_affine(vp_body, &m_pad_vb);

    let pad_alpha = clamp01(eye.transform.alpha * eye.pad_opacity * body_alpha);
    if pad_alpha > 0.001 && !eye.pieces.is_empty() {
        if let (Ok(tex_x), Ok(tex_y), Some(inv_pad)) = (
            assets.decode_rgba(eye.pad.file_x),
            assets.decode_rgba(eye.pad.file_y),
            invert_affine(&t_pad),
        ) {
            let fade_tex = eye.fade_from_pad.and_then(|fp| {
                Some((
                    assets.decode_rgba(fp.file_x).ok()?,
                    assets.decode_rgba(fp.file_y).ok()?,
                ))
            });
            let inv_lid = eye.lid.as_ref().and_then(|lid| {
                let cx = eye.translate_x + lid.cx;
                let cy = eye.translate_y + lid.cy;
                let lid_squash = [1.0, 0.0, 0.0, lid.s, 0.0, cy * (1.0 - lid.s)];
                let _ = cx;
                let m_lid_vb = mul_affine(&lid_squash, &m_pad_vb);
                invert_affine(&mul_affine(vp_body, &m_lid_vb))
            });

            let (ext_x, ext_y) = pad_extent(&eye.pieces);
            let corners = [
                apply_affine(&t_pad, -ext_x, -ext_y),
                apply_affine(&t_pad, ext_x, -ext_y),
                apply_affine(&t_pad, -ext_x, ext_y),
                apply_affine(&t_pad, ext_x, ext_y),
            ];
            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for (cx, cy) in corners {
                min_x = min_x.min(cx - 1.0);
                max_x = max_x.max(cx + 1.0);
                min_y = min_y.min(cy - 1.0);
                max_y = max_y.max(cy + 1.0);
            }
            let x0 = min_x.floor().max(0.0) as u32;
            let x1 = max_x.ceil().min(f64::from(sz)) as u32;
            let y0 = min_y.floor().max(0.0) as u32;
            let y1 = max_y.ceil().min(f64::from(sz)) as u32;

            for py in y0..y1 {
                let sy = f64::from(py) + 0.5;
                for px in x0..x1 {
                    let sx = f64::from(px) + 0.5;
                    let (lx, ly) = apply_affine(&inv_pad, sx, sy);
                    let mut isolated =
                        sample_pieces_isolated_plus_lighter(lx, ly, &eye.pieces, &tex_x, &tex_y);
                    if let Some((ref fx, ref fy)) = fade_tex {
                        let prev = sample_pieces_isolated_plus_lighter(
                            lx,
                            ly,
                            &eye.fade_from_pieces,
                            fx,
                            fy,
                        );
                        let pf = clamp01(eye.pad_fade);
                        for ch in 0..4 {
                            isolated[ch] = lerp(prev[ch], isolated[ch], pf);
                        }
                    }
                    if isolated[3] <= 1e-5 {
                        continue;
                    }
                    if let (Some(lid), Some(inv_l)) = (&eye.lid, &inv_lid) {
                        let (mx, my) = apply_affine(inv_l, sx, sy);
                        let mut mask_a = 0.0_f64;
                        for band in &lid.bands {
                            let cov = rrect_inside(mx, my, band.w, band.h, band.r) * band.alpha;
                            mask_a += cov * (1.0 - mask_a);
                        }
                        for ch in &mut isolated {
                            *ch *= clamp01(mask_a);
                        }
                    }
                    for ch in &mut isolated {
                        *ch *= pad_alpha;
                    }
                    if isolated[3] > 1e-5 {
                        blend_over_premul(&mut buf[(py * sz + px) as usize], isolated);
                    }
                }
            }
        } else if let Some(inv_pad) = invert_affine(&t_pad) {
            // Procedural dark/paper eye oval fallback when eye `.webp` pads are missing.
            let (ext_x, ext_y) = pad_extent(&eye.pieces);
            let half_w = ext_x.max(10.0) * 0.52;
            let half_h = ext_y.max(12.0) * 0.56;
            let radius = half_w.min(half_h);
            let corners = [
                apply_affine(&t_pad, -half_w - 2.0, -half_h - 2.0),
                apply_affine(&t_pad, half_w + 2.0, -half_h - 2.0),
                apply_affine(&t_pad, -half_w - 2.0, half_h + 2.0),
                apply_affine(&t_pad, half_w + 2.0, half_h + 2.0),
            ];
            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for (cx, cy) in corners {
                min_x = min_x.min(cx - 1.0);
                max_x = max_x.max(cx + 1.0);
                min_y = min_y.min(cy - 1.0);
                max_y = max_y.max(cy + 1.0);
            }
            let x0 = min_x.floor().max(0.0) as u32;
            let x1 = max_x.ceil().min(f64::from(sz)) as u32;
            let y0 = min_y.floor().max(0.0) as u32;
            let y1 = max_y.ceil().min(f64::from(sz)) as u32;
            let [er, eg, eb] = parse_hex_rgb(CLOSED_EYE_COLOR);
            let cr = f64::from(er) / 255.0;
            let cg = f64::from(eg) / 255.0;
            let cb = f64::from(eb) / 255.0;
            for py in y0..y1 {
                let sy = f64::from(py) + 0.5;
                for px in x0..x1 {
                    let sx = f64::from(px) + 0.5;
                    let (lx, ly) = apply_affine(&inv_pad, sx, sy);
                    let cov = rrect_inside(lx, ly, half_w, half_h, radius) * pad_alpha;
                    if cov > 1e-4 {
                        blend_over_premul(
                            &mut buf[(py * sz + px) as usize],
                            [cr * cov, cg * cov, cb * cov, cov],
                        );
                    }
                }
            }
        }
    }

    if let Some(closed) = eye.closed_arc {
        let arc_alpha = clamp01(eye.transform.alpha * closed.opacity * body_alpha);
        if arc_alpha > 0.001 {
            let t_arc = mul_affine(vp_body, &c_mat);
            let steps = 16_usize;
            let half_w = closed.w * 0.5;
            let mut pts = Vec::with_capacity(steps + 1);
            for i in 0..=steps {
                let t = (i as f64) / (steps as f64);
                let inv_t = 1.0 - t;
                let lx = inv_t * inv_t * (-half_w) + t * t * half_w;
                let ly = 2.0 * inv_t * t * closed.bend_y;
                pts.push(apply_affine(&t_arc, lx, ly));
            }
            let scale_est = t_arc[0].hypot(t_arc[1]).max(t_arc[2].hypot(t_arc[3]));
            rasterize_round_polyline(
                buf,
                sz,
                &pts,
                closed.stroke_width * scale_est,
                parse_hex_rgb(closed.color),
                arc_alpha,
            );
        }
    }
}

pub fn composite_plush_rgba(sample: &PlushFrameSample, pixel_size: u32) -> image::RgbaImage {
    composite_plush_rgba_with_assets(sample, pixel_size, 1.0, BundledPlushAssets::global())
}

pub fn cached_static_plush_render_image(
    sample: &PlushFrameSample,
    pixel_size: u32,
) -> Arc<gpui::RenderImage> {
    static STATIC_PLUSH_CACHE: OnceLock<Mutex<BoundedCache<Arc<gpui::RenderImage>>>> =
        OnceLock::new();
    let cache =
        STATIC_PLUSH_CACHE.get_or_init(|| Mutex::new(BoundedCache::new(MAX_FRAME_CACHE_ENTRIES)));
    let key = format!(
        "static|{:?}|{:?}|{:?}|{:?}|{}|{:.2}|{}",
        sample.character,
        sample.shape,
        sample.state,
        sample.expression,
        sample.ink_hex,
        sample.eye_scale,
        pixel_size
    );
    if let Some(hit) = cache.lock().get(&key) {
        return hit;
    }
    let rgba = composite_plush_rgba(sample, pixel_size);
    let rendered = rgba_to_gpui_render_image(rgba);
    cache.lock().insert(key, rendered.clone());
    rendered
}

/// Computes a quantized visual-pose hash of `PlushFrameSample` so periodic working/breathing/sleep
/// avatar cycles reuse cached `RenderImage` textures instead of re-compositing RGBA buffers on
/// CPU and re-uploading Metal textures every frame.
fn plush_pose_signature(sample: &PlushFrameSample, pixel_size: u32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    sample
        .character
        .as_ref()
        .map(std::mem::discriminant)
        .hash(&mut h);
    std::mem::discriminant(&sample.shape).hash(&mut h);
    std::mem::discriminant(&sample.state).hash(&mut h);
    std::mem::discriminant(&sample.expression).hash(&mut h);
    sample.ink_hex.hash(&mut h);
    sample.avant_body_asset.hash(&mut h);
    sample.apres_body_asset.hash(&mut h);
    sample.notify_color.hash(&mut h);
    pixel_size.hash(&mut h);
    ((sample.body_alpha * 32.0).round() as i32).hash(&mut h);
    ((sample.breath_sy * 120.0).round() as i32).hash(&mut h);
    ((sample.eye_scale * 50.0).round() as i32).hash(&mut h);
    std::mem::discriminant(&sample.transition_sample.corps).hash(&mut h);
    sample.transition_sample.fini.hash(&mut h);
    sample.transition_sample.bascule.hash(&mut h);
    ((sample.transition_sample.sx * 32.0).round() as i32).hash(&mut h);
    ((sample.transition_sample.sy * 32.0).round() as i32).hash(&mut h);
    ((sample.transition_sample.melange * 32.0).round() as i32).hash(&mut h);
    for eye in &sample.eyes {
        ((eye.transform.open * 32.0).round() as i32).hash(&mut h);
        ((eye.transform.alpha * 32.0).round() as i32).hash(&mut h);
        eye.transform.culled.hash(&mut h);
        for m in eye.transform.matrix {
            ((m * 16.0).round() as i32).hash(&mut h);
        }
        ((eye.pad_opacity * 32.0).round() as i32).hash(&mut h);
        ((eye.translate_x * 2.0).round() as i32).hash(&mut h);
        ((eye.translate_y * 2.0).round() as i32).hash(&mut h);
        eye.lid.is_some().hash(&mut h);
        eye.closed_arc
            .map(|a| {
                (
                    (a.opacity * 32.0).round() as i32,
                    (a.bend_y * 4.0).round() as i32,
                )
            })
            .hash(&mut h);
    }
    sample.busy_dots.len().hash(&mut h);
    for b in &sample.busy_dots {
        (
            b.x.round() as i32,
            b.y.round() as i32,
            (b.size * 2.0).round() as i32,
            (b.opacity * 16.0).round() as i32,
        )
            .hash(&mut h);
    }
    sample.sleep_zs.len().hash(&mut h);
    for z in &sample.sleep_zs {
        (
            z.x.round() as i32,
            z.y.round() as i32,
            (z.opacity * 16.0).round() as i32,
        )
            .hash(&mut h);
    }
    sample
        .notif_ball
        .as_ref()
        .map(|b| {
            (
                b.x.round() as i32,
                b.y.round() as i32,
                (b.size * 2.0).round() as i32,
                (b.opacity * 16.0).round() as i32,
            )
        })
        .hash(&mut h);
    h.finish()
}

/// Returns a cached animated plush `RenderImage` keyed by quantized visual pose along with any
/// evicted cache entries that the caller should release via `window.drop_image(...)` when their
/// `Arc::strong_count` reaches 1.
pub fn cached_animated_plush_render_image(
    sample: &PlushFrameSample,
    pixel_size: u32,
) -> (Arc<gpui::RenderImage>, Vec<Arc<gpui::RenderImage>>) {
    const MAX_ANIMATED_PLUSH_CACHE_ENTRIES: usize = 128;
    static ANIMATED_PLUSH_CACHE: OnceLock<Mutex<BoundedCache<Arc<gpui::RenderImage>>>> =
        OnceLock::new();
    let cache = ANIMATED_PLUSH_CACHE
        .get_or_init(|| Mutex::new(BoundedCache::new(MAX_ANIMATED_PLUSH_CACHE_ENTRIES)));
    let sig = plush_pose_signature(sample, pixel_size);
    let key = format!("{sig:016x}:{pixel_size}");
    if let Some(hit) = cache.lock().get(&key) {
        return (hit, Vec::new());
    }
    let rgba = composite_plush_rgba(sample, pixel_size);
    let rendered = rgba_to_gpui_render_image(rgba);
    let evicted = cache.lock().insert_returning_evicted(key, rendered.clone());
    (rendered, evicted)
}

fn cached_plush_render_image(sample: &PlushFrameSample, pixel_size: u32) -> Arc<gpui::RenderImage> {
    static FRAME_CACHE: OnceLock<Mutex<BoundedCache<Arc<gpui::RenderImage>>>> = OnceLock::new();
    let cache = FRAME_CACHE.get_or_init(|| Mutex::new(BoundedCache::new(MAX_FRAME_CACHE_ENTRIES)));
    let t_bucket = (sample.time_sec * 30.0).round() as i64;
    let tr_bucket = (sample.transition_elapsed_sec * 60.0).round() as i64;
    let key = format!(
        "{:?}|{:?}|{:?}|{:?}|{}|{}|{}|{:.2}|{}",
        sample.character,
        sample.shape,
        sample.state,
        sample.expression,
        sample.ink_hex,
        t_bucket,
        tr_bucket,
        sample.eye_scale,
        pixel_size
    );
    if let Some(hit) = cache.lock().get(&key) {
        return hit;
    }
    let rgba = composite_plush_rgba(sample, pixel_size);
    let rendered = rgba_to_gpui_render_image(rgba);
    cache.lock().insert(key, rendered.clone());
    rendered
}

/// Renders a `PlushFrameSample` into a GPUI `Div` with exact `128% × 1.15` optical framing.
pub fn render_plush_avatar_element(sample: &PlushFrameSample, size_px: f32) -> gpui::Div {
    let safe_size = if size_px.is_finite() && size_px > 0.0 {
        size_px
    } else {
        32.0
    };
    let inner_px = safe_size * 1.28 * (PLUSH_BODY_SCALE as f32);
    let offset_px = (safe_size - inner_px) * 0.5;
    let target_pixels = plush_pixels(inner_px, 2.0);
    let render_img = cached_plush_render_image(sample, target_pixels);

    div()
        .relative()
        .w(px(safe_size))
        .h(px(safe_size))
        .flex_shrink_0()
        .child(
            img(render_img)
                .absolute()
                .left(px(offset_px))
                .top(px(offset_px))
                .w(px(inner_px))
                .h(px(inner_px))
                .object_fit(ObjectFit::Contain),
        )
}

pub fn render_plush_seed_avatar(
    seed: &str,
    hue: Option<AvatarHue>,
    color: Option<&str>,
    mood: AvatarMood,
    now_sec: f64,
    reduced_motion: bool,
    size_px: f32,
) -> gpui::Div {
    let mut renderer = PlushFeltRenderer::for_seed(seed, hue, color, mood);
    renderer.set_eye_scale(small_size_eye_scale(size_px));
    let sample = renderer.sample_plush_frame(now_sec, reduced_motion);
    render_plush_avatar_element(&sample, size_px)
}
