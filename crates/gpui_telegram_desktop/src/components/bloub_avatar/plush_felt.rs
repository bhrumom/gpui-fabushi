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
    AvatarHue, AvatarMood, BloubExpression, BloubShape, EngineShapeId, PlushState, PlushTransition,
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
fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-9)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Two-material Soft-Touch Matte Vinyl & Satin Porcelain shader:
/// neutral matte-vinyl hoods & ceramic spheres take the target bot color with soft
/// designer-toy studio sheen, while chromatic bisque-porcelain faces and sculptural
/// accents (gold crown/pom-pom, sage leaf sprout, cream beret dots) stay intact with
/// a gentle 3.5% ambient hood color bounce.
#[inline]
pub fn tint_rgba_image(src: &image::RgbaImage, hex: &str) -> image::RgbaImage {
    let resolved = resolve_ink_hex(hex);
    let [tr8, tg8, tb8] = parse_hex_rgb(&resolved);
    let tr = f64::from(tr8) / 255.0;
    let tg = f64::from(tg8) / 255.0;
    let tb = f64::from(tb8) / 255.0;

    let sh = [
        (tr * 0.48 + 0.030).min(1.0),
        (tg * 0.48 + 0.026).min(1.0),
        (tb * 0.48 + 0.038).min(1.0),
    ];
    let mid = [
        (tr * 0.94 + 0.048).min(1.0),
        (tg * 0.94 + 0.048).min(1.0),
        (tb * 0.94 + 0.052).min(1.0),
    ];
    let hi = [
        lerp(tr, 0.992, 0.48),
        lerp(tg, 0.986, 0.48),
        lerp(tb, 0.990, 0.46),
    ];

    let mut out = src.clone();
    for px in out.chunks_exact_mut(4) {
        if px[3] == 0 {
            continue;
        }
        let r = f64::from(px[0]) / 255.0;
        let g = f64::from(px[1]) / 255.0;
        let b = f64::from(px[2]) / 255.0;
        let lum = 0.299 * r + 0.587 * g + 0.114 * b;
        let chroma = r.max(g).max(b) - r.min(g).min(b);
        let preserve = smoothstep(0.026, 0.068, chroma);

        let l_adj = lum.clamp(0.0, 1.0).powf(0.88);
        let (mut vr, mut vg, mut vb) = if l_adj < 0.62 {
            let t = l_adj / 0.62;
            (lerp(sh[0], mid[0], t), lerp(sh[1], mid[1], t), lerp(sh[2], mid[2], t))
        } else {
            let t = (l_adj - 0.62) / 0.38;
            (lerp(mid[0], hi[0], t), lerp(mid[1], hi[1], t), lerp(mid[2], hi[2], t))
        };
        if lum > 0.78 {
            let sheen = ((lum - 0.78) / 0.22).clamp(0.0, 1.0).powi(2) * 0.15;
            vr = lerp(vr, 1.0, sheen);
            vg = lerp(vg, 0.992, sheen);
            vb = lerp(vb, 0.985, sheen);
        }

        let fr = lerp(r, mid[0], 0.035);
        let fg = lerp(g, mid[1], 0.035);
        let fb = lerp(b, mid[2], 0.035);

        let out_r = lerp(vr, fr, preserve);
        let out_g = lerp(vg, fg, preserve);
        let out_b = lerp(vb, fb, preserve);
        px[0] = (out_r.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8;
        px[1] = (out_g.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8;
        px[2] = (out_b.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8;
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
fn blend_over_premul(dst: &mut [f64; 4], src: [f64; 4]) {
    let inv_a = (1.0 - src[3]).clamp(0.0, 1.0);
    for i in 0..4 {
        dst[i] = (src[i] + dst[i] * inv_a).clamp(0.0, 1.0);
    }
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

/// CPU RGBA8 compositor for `PlushFrameSample` using an explicit `BundledPlushAssets` root
/// (legacy vinyl-porcelain doll fallback; default app rendering routes through
/// `composite_plush_rgba` and `shanhaijing_renderer`).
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

        paint_doll_face_overlay(&mut buf, sz, sample, body_sx, body_sy, body_alpha);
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

/// Measured porcelain face oval anchor `(cx, cy, rx, ry)` in normalized `[0, 1]` asset coordinates
/// for each of the 14 collectible matte-vinyl hooded doll sculpts.
fn doll_face_anchor(shape: EngineShapeId) -> (f64, f64, f64, f64) {
    match shape {
        EngineShapeId::Meduse => (0.496, 0.445, 0.160, 0.107),
        EngineShapeId::Losange => (0.499, 0.410, 0.160, 0.137),
        EngineShapeId::Fantome => (0.496, 0.397, 0.163, 0.134),
        EngineShapeId::Carre => (0.495, 0.400, 0.167, 0.139),
        EngineShapeId::Galet => (0.495, 0.400, 0.161, 0.137),
        _ => (0.496, 0.400, 0.164, 0.138),
    }
}

fn paint_soft_gaussian_ellipse(
    buf: &mut [[f64; 4]],
    sz: u32,
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    rgb_f: [f64; 3],
    peak_alpha: f64,
) {
    if rx <= 0.5 || ry <= 0.5 || peak_alpha <= 0.001 {
        return;
    }
    let x0 = (cx - rx * 1.4).floor().max(0.0) as u32;
    let x1 = (cx + rx * 1.4).ceil().min(f64::from(sz)) as u32;
    let y0 = (cy - ry * 1.4).floor().max(0.0) as u32;
    let y1 = (cy + ry * 1.4).ceil().min(f64::from(sz)) as u32;
    for py in y0..y1 {
        let dy = (f64::from(py) + 0.5 - cy) / ry;
        let dy2 = dy * dy;
        for px in x0..x1 {
            let dx = (f64::from(px) + 0.5 - cx) / rx;
            let d2 = dx * dx + dy2;
            if d2 >= 2.0 {
                continue;
            }
            let a = (-d2 * 2.15).exp() * peak_alpha;
            if a > 1e-4 {
                blend_over_premul(
                    &mut buf[(py * sz + px) as usize],
                    [rgb_f[0] * a, rgb_f[1] * a, rgb_f[2] * a, a],
                );
            }
        }
    }
}

fn paint_filled_aa_ellipse(
    buf: &mut [[f64; 4]],
    sz: u32,
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    rgb_f: [f64; 3],
    opacity: f64,
) {
    if rx <= 0.25 || ry <= 0.25 || opacity <= 0.001 {
        return;
    }
    let x0 = (cx - rx - 1.5).floor().max(0.0) as u32;
    let x1 = (cx + rx + 1.5).ceil().min(f64::from(sz)) as u32;
    let y0 = (cy - ry - 1.5).floor().max(0.0) as u32;
    let y1 = (cy + ry + 1.5).ceil().min(f64::from(sz)) as u32;
    let min_r = rx.min(ry).max(0.5);
    for py in y0..y1 {
        let dy = (f64::from(py) + 0.5 - cy) / ry;
        let dy2 = dy * dy;
        for px in x0..x1 {
            let dx = (f64::from(px) + 0.5 - cx) / rx;
            let dist_norm = (dx * dx + dy2).sqrt();
            let dist_px = (dist_norm - 1.0) * min_r;
            let cov = clamp01(0.5 - dist_px) * opacity;
            if cov > 1e-4 {
                blend_over_premul(
                    &mut buf[(py * sz + px) as usize],
                    [rgb_f[0] * cov, rgb_f[1] * cov, rgb_f[2] * cov, cov],
                );
            }
        }
    }
}

fn paint_glossy_obsidian_eye(
    buf: &mut [[f64; 4]],
    sz: u32,
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    opacity: f64,
    bright_sparkle: bool,
) {
    if rx <= 0.35 || ry <= 0.35 || opacity <= 0.001 {
        return;
    }
    let x0 = (cx - rx - 1.5).floor().max(0.0) as u32;
    let x1 = (cx + rx + 1.5).ceil().min(f64::from(sz)) as u32;
    let y0 = (cy - ry - 1.5).floor().max(0.0) as u32;
    let y1 = (cy + ry + 1.5).ceil().min(f64::from(sz)) as u32;
    let min_r = rx.min(ry).max(0.5);
    for py in y0..y1 {
        let dy = (f64::from(py) + 0.5 - cy) / ry;
        let dy2 = dy * dy;
        for px in x0..x1 {
            let dx = (f64::from(px) + 0.5 - cx) / rx;
            let dist_norm = (dx * dx + dy2).sqrt();
            let dist_px = (dist_norm - 1.0) * min_r;
            let cov = clamp01(0.5 - dist_px) * opacity;
            if cov <= 1e-4 {
                continue;
            }
            // Subtle resin dome shading: rich deep obsidian rim with warm velvet sheen lower-right
            let dome = clamp01(0.5 + 0.35 * dx + 0.42 * dy);
            let r = lerp(0.090, 0.195, dome);
            let g = lerp(0.070, 0.155, dome);
            let b = lerp(0.112, 0.225, dome);
            blend_over_premul(
                &mut buf[(py * sz + px) as usize],
                [r * cov, g * cov, b * cov, cov],
            );
        }
    }

    // Crisp upper-left studio catchlight + tiny secondary crystal gleam
    let main_r = (min_r * if bright_sparkle { 0.35 } else { 0.31 }).max(0.65);
    paint_filled_aa_ellipse(
        buf,
        sz,
        cx - rx * 0.27,
        cy - ry * 0.28,
        main_r,
        main_r * 0.94,
        [1.0, 0.996, 1.0],
        opacity * 0.96,
    );
    if min_r >= 2.2 {
        let sec_r = (min_r * 0.145).max(0.5);
        paint_filled_aa_ellipse(
            buf,
            sz,
            cx + rx * 0.27,
            cy + ry * 0.26,
            sec_r,
            sec_r,
            [1.0, 0.97, 0.99],
            opacity * 0.72,
        );
    }
}

fn paint_quad_bezier_arc(
    buf: &mut [[f64; 4]],
    sz: u32,
    p0: (f64, f64),
    ctrl: (f64, f64),
    p1: (f64, f64),
    stroke_px: f64,
    rgb8: [u8; 3],
    opacity: f64,
) {
    let steps = 16_usize;
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = (i as f64) / (steps as f64);
        let it = 1.0 - t;
        let x = it * it * p0.0 + 2.0 * it * t * ctrl.0 + t * t * p1.0;
        let y = it * it * p0.1 + 2.0 * it * t * ctrl.1 + t * t * p1.1;
        pts.push((x, y));
    }
    rasterize_round_polyline(buf, sz, &pts, stroke_px, rgb8, opacity);
}

/// Paints the collectible vinyl-porcelain doll's live facial features (soft watercolor cheek
/// blush, glossy obsidian resin bead eyes with twin specular catchlights, blink/wink/asleep
/// lash curves, and a warm approachable smile) pixel-anchored to the sculpted porcelain face.
fn paint_doll_face_overlay(
    buf: &mut [[f64; 4]],
    sz: u32,
    sample: &PlushFrameSample,
    body_sx: f64,
    body_sy: f64,
    body_alpha: f64,
) {
    if body_alpha <= 0.001 {
        return;
    }
    let sz_f = f64::from(sz);
    let active_shape = match sample.character {
        Some(ch) => ch.spec().engine_shape,
        None => sample.shape,
    };
    let (fn_cx, fn_cy, fn_rx, fn_ry) = doll_face_anchor(active_shape);
    let cx = (0.5 + (fn_cx - 0.5) * body_sx) * sz_f;
    let cy = (0.5 + (fn_cy - 0.5) * body_sy) * sz_f;
    let rx = fn_rx * body_sx.abs() * sz_f;
    let ry = fn_ry * body_sy.abs() * sz_f;
    if rx < 2.0 || ry < 2.0 {
        return;
    }

    let gx = (sample.gaze.yaw / 36.0).clamp(-1.0, 1.0) * rx * 0.13;
    let gy = (-sample.gaze.pitch / 36.0).clamp(-1.0, 1.0) * ry * 0.11;
    let eye_opt = sample.eye_scale.clamp(0.95, 1.24);

    // 1. Soft rosy watercolor cheek blush
    let blush_strength = match sample.expression {
        BloubExpression::Heureux
        | BloubExpression::Hilare
        | BloubExpression::Excite
        | BloubExpression::Timide
        | BloubExpression::Fier => 0.36,
        BloubExpression::Somnolent | BloubExpression::Triste | BloubExpression::Colere => 0.18,
        _ if sample.state == PlushState::Wink => 0.35,
        _ if sample.state == PlushState::Asleep || sample.state == PlushState::Failed => 0.18,
        _ => 0.28,
    } * body_alpha;
    let blush_rx = rx * 0.22;
    let blush_ry = ry * 0.15;
    let blush_y = cy + gy * 0.45 + ry * 0.23;
    let blush_dx = rx * 0.50;
    for sign in [-1.0_f64, 1.0_f64] {
        paint_soft_gaussian_ellipse(
            buf,
            sz,
            cx + gx * 0.45 + sign * blush_dx,
            blush_y,
            blush_rx,
            blush_ry,
            [0.955, 0.525, 0.565],
            blush_strength,
        );
    }

    // 2. Glossy obsidian bead eyes (or expressive smiling/winking/sleeping curved arcs)
    let eye_spread = rx * 0.375;
    let eye_y = cy + gy + ry * 0.015;
    let base_r = (rx * 0.145 * eye_opt).max(1.2);
    let is_wide = sample.state == PlushState::Wide
        || matches!(
            sample.expression,
            BloubExpression::Surpris | BloubExpression::Excite | BloubExpression::Effraye
        );
    let is_happy_closed = matches!(
        sample.expression,
        BloubExpression::Heureux | BloubExpression::Hilare
    );
    let is_worried = sample.state == PlushState::Failed
        || matches!(
            sample.expression,
            BloubExpression::Triste | BloubExpression::Colere | BloubExpression::Effraye
        );

    for (side_idx, eye) in sample.eyes.iter().enumerate() {
        let sign = if side_idx == 0 { -1.0_f64 } else { 1.0_f64 };
        let eye_alpha = clamp01(eye.transform.alpha * body_alpha);
        if eye.transform.culled || eye_alpha <= 0.001 {
            continue;
        }
        let ex = cx + gx + sign * eye_spread;
        let ey = eye_y;
        let open = eye.transform.open.clamp(0.0, 1.0);
        let is_wink_eye = sample.state == PlushState::Wink && side_idx == 1;
        let is_asleep =
            sample.state == PlushState::Asleep || sample.expression == BloubExpression::Somnolent;
        let draw_closed_arc = is_wink_eye
            || is_asleep
            || is_happy_closed
            || open < 0.30
            || eye.closed_arc.is_some_and(|a| a.opacity > 0.40);

        if draw_closed_arc {
            let arc_w = base_r * 1.15;
            let stroke_px = (base_r * 0.44).clamp(1.25, 9.0);
            if is_asleep {
                // Peaceful resting downward sleep lashes `︶`
                paint_quad_bezier_arc(
                    buf,
                    sz,
                    (ex - arc_w, ey - base_r * 0.12),
                    (ex, ey + base_r * 0.72),
                    (ex + arc_w, ey - base_r * 0.12),
                    stroke_px,
                    [42, 32, 44],
                    eye_alpha,
                );
            } else {
                // Cheerful winking / happy / blink upward curve `◠`
                paint_quad_bezier_arc(
                    buf,
                    sz,
                    (ex - arc_w, ey + base_r * 0.24),
                    (ex, ey - base_r * 0.88),
                    (ex + arc_w, ey + base_r * 0.24),
                    stroke_px,
                    [34, 26, 36],
                    eye_alpha,
                );
            }
        } else {
            let scale_boost = if is_wide {
                1.14
            } else if sample.expression == BloubExpression::Curieux && side_idx == 1 {
                1.08
            } else if sample.expression == BloubExpression::Blase {
                0.92
            } else {
                1.0
            };
            let erx = base_r * 0.96 * scale_boost;
            let ery = (base_r * 1.05 * scale_boost * open.clamp(0.32, 1.0)).max(1.0);
            paint_glossy_obsidian_eye(buf, sz, ex, ey, erx, ery, eye_alpha, is_wide);

            if is_worried {
                let brow_y = ey - ery * 1.48;
                let tilt = if sample.expression == BloubExpression::Colere {
                    -sign * base_r * 0.34
                } else {
                    sign * base_r * 0.32
                };
                rasterize_round_polyline(
                    buf,
                    sz,
                    &[
                        (ex - base_r * 0.85, brow_y - tilt),
                        (ex + base_r * 0.85, brow_y + tilt),
                    ],
                    (base_r * 0.30).clamp(1.0, 6.0),
                    [74, 52, 56],
                    eye_alpha * 0.82,
                );
            }
        }
    }

    // 3. Sweet delicate Muse-style smile / expression mouth
    let mx = cx + gx * 0.72;
    let my = cy + gy * 0.65 + ry * 0.24;
    let stroke_m = (rx * 0.044).clamp(1.15, 7.5);
    let mouth_rgb = [58, 40, 46];
    if sample.state == PlushState::Wide
        || matches!(
            sample.expression,
            BloubExpression::Surpris | BloubExpression::Effraye
        )
    {
        paint_filled_aa_ellipse(
            buf,
            sz,
            mx,
            my + ry * 0.04,
            (rx * 0.075).max(1.1),
            (ry * 0.090).max(1.1),
            [0.34, 0.21, 0.24],
            body_alpha * 0.88,
        );
    } else if is_worried {
        let mw = rx * 0.145;
        paint_quad_bezier_arc(
            buf,
            sz,
            (mx - mw, my + ry * 0.08),
            (mx, my - ry * 0.08),
            (mx + mw, my + ry * 0.08),
            stroke_m,
            mouth_rgb,
            body_alpha * 0.88,
        );
    } else if sample.state == PlushState::Asleep
        || sample.expression == BloubExpression::Somnolent
    {
        let mw = rx * 0.11;
        paint_quad_bezier_arc(
            buf,
            sz,
            (mx - mw, my),
            (mx, my + ry * 0.07),
            (mx + mw, my),
            stroke_m * 0.9,
            mouth_rgb,
            body_alpha * 0.78,
        );
    } else if is_happy_closed
        || sample.state == PlushState::Wink
        || sample.expression == BloubExpression::Excite
    {
        let mw = rx * 0.19;
        paint_quad_bezier_arc(
            buf,
            sz,
            (mx - mw, my - ry * 0.02),
            (mx, my + ry * 0.22),
            (mx + mw, my - ry * 0.02),
            stroke_m,
            mouth_rgb,
            body_alpha * 0.94,
        );
    } else {
        let mw = rx * 0.165;
        paint_quad_bezier_arc(
            buf,
            sz,
            (mx - mw, my - ry * 0.01),
            (mx, my + ry * 0.16),
            (mx + mw, my - ry * 0.01),
            stroke_m,
            mouth_rgb,
            body_alpha * 0.92,
        );
    }
}

/// Default CPU RGBA8 bot avatar compositor: routes directly to the pure-code 2.5D Head Cases
/// editorial ink & Ben-Day halftone compositor (`head_cases_renderer`) across all 30 characters
/// (12 Buddhist Sutra + 18 Crew &《山海经》) with zero external bitmap dependencies.
pub fn composite_plush_rgba(sample: &PlushFrameSample, pixel_size: u32) -> image::RgbaImage {
    super::head_cases_renderer::try_composite_head_case_from_plush(sample, pixel_size, 1.0)
}

/// Permanently caches static 0-FPS full-bleed circular 2.5D Head Cases avatar frames keyed by
/// `(head_case_id, asleep, notify, failed, responded, pixel_size)` so idle sidebar rows consume 0% CPU.
pub fn cached_static_head_case_render_image(
    id: fabushi_ui_specs::avatar::head_cases::HeadCaseId,
    asleep: bool,
    notify: bool,
    failed: bool,
    responded: bool,
    pixel_size: u32,
) -> Arc<gpui::RenderImage> {
    static STATIC_HC_CACHE: OnceLock<Mutex<BoundedCache<Arc<gpui::RenderImage>>>> = OnceLock::new();
    let cache =
        STATIC_HC_CACHE.get_or_init(|| Mutex::new(BoundedCache::new(MAX_FRAME_CACHE_ENTRIES)));
    let key = format!(
        "hc|{}|{}|{}|{}|{}|{}",
        id.as_str(),
        u8::from(asleep),
        u8::from(notify),
        u8::from(failed),
        u8::from(responded),
        pixel_size
    );
    if let Some(hit) = cache.lock().get(&key) {
        return hit;
    }
    let mut input = fabushi_ui_specs::avatar::head_cases::HeadCaseMotionInput::calm(
        id,
        0.0,
        pixel_size >= 112,
    );
    input.asleep = asleep;
    input.waiting = notify;
    input.failed = failed;
    input.responded = responded;
    input.mood = if failed {
        AvatarMood::Failed
    } else if notify {
        AvatarMood::Waiting
    } else if asleep {
        AvatarMood::Asleep
    } else if responded {
        AvatarMood::Responded
    } else {
        AvatarMood::Idle
    };
    input.reduced_motion = true;
    let rgba = super::head_cases_renderer::composite_head_case_live(&input, pixel_size, 1.0, true);
    let rendered = rgba_to_gpui_render_image(rgba);
    let evicted = cache
        .lock()
        .insert_returning_evicted(key, rendered.clone());
    crate::ui::enqueue_evicted_render_images(evicted);
    rendered
}

/// Permanently caches static 0-FPS full-bleed circular《山海经》avatar frames keyed by
/// `(beast, asleep, notify, failed, pixel_size)` (legacy compatibility helper).
pub fn cached_static_shanhaijing_render_image(
    beast: fabushi_ui_specs::avatar::shanhaijing::ShanhaijingBeastId,
    asleep: bool,
    notify: bool,
    failed: bool,
    pixel_size: u32,
) -> Option<Arc<gpui::RenderImage>> {
    static STATIC_SHJ_CACHE: OnceLock<Mutex<BoundedCache<Arc<gpui::RenderImage>>>> =
        OnceLock::new();
    let cache =
        STATIC_SHJ_CACHE.get_or_init(|| Mutex::new(BoundedCache::new(MAX_FRAME_CACHE_ENTRIES)));
    let key = format!(
        "shj|{}|{}|{}|{}|{}",
        beast.as_str(),
        u8::from(asleep),
        u8::from(notify),
        u8::from(failed),
        pixel_size
    );
    if let Some(hit) = cache.lock().get(&key) {
        return Some(hit);
    }
    let mut input = fabushi_ui_specs::avatar::shanhaijing::ShanhaijingMotionInput::calm(
        beast,
        0.0,
        pixel_size >= 112,
    );
    input.asleep = asleep;
    input.notify = notify;
    input.failed = failed;
    input.reduced_motion = true;
    let rgba = super::shanhaijing_renderer::composite_shanhaijing_live(&input, pixel_size, 1.0)?;
    let rendered = rgba_to_gpui_render_image(rgba);
    let evicted = cache
        .lock()
        .insert_returning_evicted(key, rendered.clone());
    crate::ui::enqueue_evicted_render_images(evicted);
    Some(rendered)
}

pub fn cached_static_plush_render_image(
    sample: &PlushFrameSample,
    pixel_size: u32,
) -> Arc<gpui::RenderImage> {
    let head_case = fabushi_ui_specs::avatar::head_cases::HeadCaseId::resolve(
        sample.character,
        sample.shape,
    );
    cached_static_head_case_render_image(
        head_case,
        sample.state == PlushState::Asleep,
        sample.state == PlushState::Notify || sample.notif_ball.is_some(),
        sample.state == PlushState::Failed,
        sample.state == PlushState::Idle && sample.expression == BloubExpression::Heureux,
        pixel_size,
    )
}

/// Bounded periodic phase quantization for Head Cases &《山海经》frames routed through
/// `cached_animated_plush_render_image`: `Winged` uses its exact `4.6s` wing cycle (`55` buckets
/// @ 12 Hz) and other rigs use `6.0s` (`72` buckets @ 12 Hz), keeping the working set well below
/// `MAX_ANIMATED_PLUSH_CACHE_ENTRIES` (`256`) so active animations achieve >95% steady-state hits.
const MAX_ANIMATED_PLUSH_CACHE_ENTRIES: usize = 256;
const SHJ_PLUSH_PHASE_STEPS_PER_SEC: f64 = 12.0;
const SHJ_PLUSH_DEFAULT_CYCLE_SEC: f64 = 6.0;
const SHJ_PLUSH_WINGED_CYCLE_SEC: f64 =
    fabushi_ui_specs::avatar::shanhaijing::SHANHAIJING_WING_PERIOD_SEC;

#[inline]
fn shanhaijing_plush_reduced_motion(sample: &PlushFrameSample, t: f64) -> bool {
    let thinking = sample.state == PlushState::Thinking;
    t <= 1e-6
        || ((t - sample.state.frozen_pose_time()).abs() < 1e-9
            && (sample.breath_sy - 1.0).abs() < 1e-9
            && !thinking)
}

#[inline]
fn shanhaijing_plush_phase_bucket(
    beast: fabushi_ui_specs::avatar::shanhaijing::ShanhaijingBeastId,
    time_sec: f64,
    reduced_motion: bool,
) -> (u32, f64) {
    if reduced_motion || !time_sec.is_finite() {
        return (0, 0.0);
    }
    let cycle_sec = match beast.spec().rig_kind {
        fabushi_ui_specs::avatar::shanhaijing::ShanhaijingRigKind::Winged => {
            SHJ_PLUSH_WINGED_CYCLE_SEC
        }
        _ => SHJ_PLUSH_DEFAULT_CYCLE_SEC,
    };
    let max_buckets = (cycle_sec * SHJ_PLUSH_PHASE_STEPS_PER_SEC)
        .round()
        .max(1.0) as u32;
    let wrapped = time_sec.max(0.0).rem_euclid(cycle_sec);
    let bucket = ((wrapped * SHJ_PLUSH_PHASE_STEPS_PER_SEC).floor() as u32) % max_buckets;
    // Half-step offset ensures bucket 0 stays strictly > 1e-6 so `from_plush_sample` does not
    // misclassify an animated frame as `reduced_motion`.
    let quantized_time = (f64::from(bucket) + 0.5) / SHJ_PLUSH_PHASE_STEPS_PER_SEC;
    (bucket, quantized_time)
}

/// Computes a quantized visual-pose hash of `PlushFrameSample` so periodic working/breathing/sleep
/// avatar cycles reuse cached `RenderImage` textures instead of re-compositing RGBA buffers on
/// CPU and re-uploading GPU textures every frame.
fn plush_pose_signature(sample: &PlushFrameSample, pixel_size: u32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let head_case = fabushi_ui_specs::avatar::head_cases::HeadCaseId::resolve(
        sample.character,
        sample.shape,
    );
    let beast = fabushi_ui_specs::avatar::shanhaijing::ShanhaijingBeastId::resolve(
        sample.character,
        sample.shape,
    );
    let t = if sample.time_sec.is_finite() {
        sample.time_sec.max(0.0)
    } else {
        0.0
    };
    let reduced_motion = shanhaijing_plush_reduced_motion(sample, t);
    let (phase_bucket, _) = shanhaijing_plush_phase_bucket(beast, t, reduced_motion);
    let asleep = sample.state == PlushState::Asleep;
    let thinking = sample.state == PlushState::Thinking;

    "hc_plush_v1".hash(&mut h);
    (head_case.index() as u8).hash(&mut h);
    pixel_size.hash(&mut h);
    std::mem::discriminant(&sample.state).hash(&mut h);
    sample.notif_ball.is_some().hash(&mut h);
    (sample.state == PlushState::Idle && sample.expression == BloubExpression::Heureux)
        .hash(&mut h);
    reduced_motion.hash(&mut h);
    phase_bucket.hash(&mut h);
    if !asleep && !thinking && (sample.gaze.yaw.abs() > 1.5 || sample.gaze.pitch.abs() > 1.5) {
        true.hash(&mut h);
        ((((sample.gaze.yaw + 26.0) / 16.0).clamp(-1.0, 1.0) * 12.0).round() as i8).hash(&mut h);
        ((((10.0 - sample.gaze.pitch) / 13.0).clamp(-1.0, 1.0) * 12.0).round() as i8)
            .hash(&mut h);
    } else {
        false.hash(&mut h);
    }
    h.finish()
}

fn cached_animated_plush_render_image_with_hit(
    sample: &PlushFrameSample,
    pixel_size: u32,
) -> (Arc<gpui::RenderImage>, Vec<Arc<gpui::RenderImage>>, bool) {
    static ANIMATED_PLUSH_CACHE: OnceLock<Mutex<BoundedCache<Arc<gpui::RenderImage>>>> =
        OnceLock::new();
    let cache = ANIMATED_PLUSH_CACHE
        .get_or_init(|| Mutex::new(BoundedCache::new(MAX_ANIMATED_PLUSH_CACHE_ENTRIES)));
    let sig = plush_pose_signature(sample, pixel_size);
    let key = format!("{sig:016x}:{pixel_size}");
    if let Some(hit) = cache.lock().get(&key) {
        return (hit, Vec::new(), true);
    }
    let beast = fabushi_ui_specs::avatar::shanhaijing::ShanhaijingBeastId::resolve(
        sample.character,
        sample.shape,
    );
    let t = if sample.time_sec.is_finite() {
        sample.time_sec.max(0.0)
    } else {
        0.0
    };
    let reduced_motion = shanhaijing_plush_reduced_motion(sample, t);
    let rgba = if reduced_motion {
        composite_plush_rgba(sample, pixel_size)
    } else {
        let (_, q_time) = shanhaijing_plush_phase_bucket(beast, t, false);
        let mut quantized = sample.clone();
        quantized.time_sec = q_time;
        composite_plush_rgba(&quantized, pixel_size)
    };
    let rendered = rgba_to_gpui_render_image(rgba);
    let evicted = cache.lock().insert_returning_evicted(key, rendered.clone());
    (rendered, evicted, false)
}

/// Returns a cached animated plush `RenderImage` keyed by quantized visual pose along with any
/// evicted cache entries that the caller should release via `window.drop_image(...)` when their
/// `Arc::strong_count` reaches 1.
pub fn cached_animated_plush_render_image(
    sample: &PlushFrameSample,
    pixel_size: u32,
) -> (Arc<gpui::RenderImage>, Vec<Arc<gpui::RenderImage>>) {
    let (img, evicted, _) = cached_animated_plush_render_image_with_hit(sample, pixel_size);
    (img, evicted)
}

fn engine_shape_to_prism_shape(shape: EngineShapeId) -> fabushi_ui_specs::avatar::PrismShapeId {
    use fabushi_ui_specs::avatar::PrismShapeId;
    match shape {
        EngineShapeId::Cercle => PrismShapeId::Bell,
        EngineShapeId::Squircle => PrismShapeId::Camera,
        EngineShapeId::Galet => PrismShapeId::Teacup,
        EngineShapeId::Capsule => PrismShapeId::Rocket,
        EngineShapeId::Hexagone => PrismShapeId::Prism,
        EngineShapeId::Nuage => PrismShapeId::Balloon,
        EngineShapeId::Triangle => PrismShapeId::Paperplane,
        EngineShapeId::Losange => PrismShapeId::Kite,
        EngineShapeId::Pentagone => PrismShapeId::Crown,
        EngineShapeId::Carre => PrismShapeId::Lantern,
        EngineShapeId::Fantome => PrismShapeId::Umbrella,
        EngineShapeId::Meduse => PrismShapeId::Mushroom,
        EngineShapeId::Poulpe => PrismShapeId::Earphone,
        EngineShapeId::Goutte => PrismShapeId::Boat,
    }
}

/// Renders a `PlushFrameSample` into a GPUI `Div` using the active Fabushi Prism 3D-SDF renderer
/// so legacy callers never leak retired 2.5D Head Cases medallions onto desktop surfaces.
pub fn render_plush_avatar_element(sample: &PlushFrameSample, size_px: f32) -> gpui::Div {
    use fabushi_ui_specs::avatar::{PrismColorId, PrismFinish, PrismShapeId};
    let safe_size = if size_px.is_finite() && size_px > 0.0 {
        size_px
    } else {
        32.0
    };
    let target_pixels = plush_pixels(safe_size, 2.0);
    let shape = sample
        .character
        .map(|ch| PrismShapeId::from_seed(ch.as_str()))
        .unwrap_or_else(|| engine_shape_to_prism_shape(sample.shape));
    let color_hint = (!sample.ink_hex.trim().is_empty()).then_some(sample.ink_hex.as_str());
    let seed_hint = sample.character.map(|ch| ch.as_str()).unwrap_or("");
    let color = PrismColorId::resolve(color_hint, shape, seed_hint);
    let mood = match sample.state {
        PlushState::Asleep => AvatarMood::Asleep,
        PlushState::Failed => AvatarMood::Failed,
        PlushState::Notify => AvatarMood::Waiting,
        PlushState::Thinking => AvatarMood::Working,
        _ => AvatarMood::Idle,
    };
    let render_img = super::prism_renderer::cached_static_prism_render_image(
        shape,
        color,
        PrismFinish::SilkyHolo,
        mood,
        target_pixels,
    );

    div()
        .relative()
        .w(px(safe_size))
        .h(px(safe_size))
        .flex_shrink_0()
        .child(
            img(render_img)
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .w(px(safe_size))
                .h(px(safe_size))
                .object_fit(ObjectFit::Contain),
        )
}

/// Renders a deterministic Fabushi Prism 3D (or Candy Vinyl 3D when a Candy colorway is passed)
/// avatar for `(seed, hue, color, mood)` across catalog, marketplace, and assistant lists.
pub fn render_plush_seed_avatar(
    seed: &str,
    hue: Option<AvatarHue>,
    color: Option<&str>,
    mood: AvatarMood,
    _now_sec: f64,
    _reduced_motion: bool,
    size_px: f32,
) -> gpui::Div {
    use fabushi_ui_specs::avatar::{
        CandyColorId, CandyFinish, PrismColorId, PrismFinish, PrismShapeId,
    };
    let safe_size = if size_px.is_finite() && size_px > 0.0 {
        size_px
    } else {
        32.0
    };
    let clean_seed = if seed.trim().is_empty() {
        "agent"
    } else {
        seed.trim()
    };
    let target_pixels = plush_pixels(safe_size, 2.0);
    let shape = PrismShapeId::from_seed(clean_seed);
    let color_hint = color
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| hue.map(AvatarHue::label));
    let render_img = if let Some(candy_col) = color_hint.and_then(CandyColorId::parse) {
        super::prism_renderer::cached_static_candy_render_image(
            shape,
            candy_col,
            CandyFinish::Vinyl,
            mood,
            target_pixels,
        )
    } else {
        let prism_col = PrismColorId::resolve(color_hint, shape, clean_seed);
        super::prism_renderer::cached_static_prism_render_image(
            shape,
            prism_col,
            PrismFinish::SilkyHolo,
            mood,
            target_pixels,
        )
    };

    div()
        .relative()
        .w(px(safe_size))
        .h(px(safe_size))
        .flex_shrink_0()
        .child(
            img(render_img)
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .w(px(safe_size))
                .h(px(safe_size))
                .object_fit(ObjectFit::Contain),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn animated_plush_cache_fits_loop_buckets_and_hits_over_95_percent() {
        // Unconditional math guard: quantized phase buckets for both Winged (4.6s) and
        // non-Winged (6.0s) beasts fit strictly inside `MAX_ANIMATED_PLUSH_CACHE_ENTRIES`
        // (fixing the legacy 480-bucket > 128-cap 0% hit-rate bug).
        for (beast, max_expected_buckets) in [
            (
                fabushi_ui_specs::avatar::shanhaijing::ShanhaijingBeastId::Phoenix,
                56usize,
            ),
            (
                fabushi_ui_specs::avatar::shanhaijing::ShanhaijingBeastId::Dragon,
                73usize,
            ),
        ] {
            let mut buckets = HashSet::new();
            for step in 0..480 {
                let t = 0.05 + (step as f64) * 0.05;
                let (bucket, q_t) = shanhaijing_plush_phase_bucket(beast, t, false);
                assert!(q_t > 1e-6, "animated bucket time must stay > 1e-6");
                buckets.insert(bucket);
            }
            assert!(
                buckets.len() <= max_expected_buckets
                    && buckets.len() < MAX_ANIMATED_PLUSH_CACHE_ENTRIES,
                "{beast:?} phase buckets {} exceeded bound {}",
                buckets.len(),
                max_expected_buckets
            );
        }

        if !super::super::shanhaijing_renderer::shanhaijing_assets_available() {
            return;
        }

        // Verify unique signature cardinality across a long 24s animation fits comfortably inside
        // `MAX_ANIMATED_PLUSH_CACHE_ENTRIES`.
        for (character, max_expected_buckets) in [
            (PlushCharacterId::Cloe, 56usize), // Phoenix (Winged): 4.6s * 12Hz = 55 buckets
            (PlushCharacterId::Nexo, 73usize), // Dragon (Serpent): 6.0s * 12Hz = 72 buckets
        ] {
            let mut renderer = PlushFeltRenderer::for_character(character, PlushState::Thinking);
            let mut unique_sigs = HashSet::new();
            for step in 0..480 {
                let t = 0.05 + (step as f64) * 0.05;
                let sample = renderer.sample_plush_frame(t, false);
                unique_sigs.insert(plush_pose_signature(&sample, 64));
            }
            assert!(
                unique_sigs.len() <= max_expected_buckets
                    && unique_sigs.len() < MAX_ANIMATED_PLUSH_CACHE_ENTRIES,
                "{character:?} unique pose signatures {} exceeded bound {}",
                unique_sigs.len(),
                max_expected_buckets
            );
        }

        // End-to-end cache hit test across warm-up + steady-state cycles at 20 FPS (48px).
        let mut renderer = PlushFeltRenderer::for_character(PlushCharacterId::Cloe, PlushState::Thinking);
        // Warm 1 full Winged cycle (4.6s @ 20 FPS = 92 frames)
        for step in 0..96 {
            let t = 0.05 + (step as f64) * 0.05;
            let sample = renderer.sample_plush_frame(t, false);
            let _ = cached_animated_plush_render_image_with_hit(&sample, 48);
        }
        // Measure steady-state hit rate over next 200 frames (10s)
        let mut hits = 0usize;
        let total = 200usize;
        let mut prev_ref: Option<(u64, Arc<gpui::RenderImage>)> = None;
        for step in 96..(96 + total) {
            let t = 0.05 + (step as f64) * 0.05;
            let sample = renderer.sample_plush_frame(t, false);
            let sig = plush_pose_signature(&sample, 48);
            let (img, evicted, hit) = cached_animated_plush_render_image_with_hit(&sample, 48);
            if hit {
                hits += 1;
            }
            assert!(evicted.is_empty(), "warm single-beast cycle must not thrash/evict");
            if let Some((prev_sig, ref prev_img)) = prev_ref {
                if prev_sig == sig {
                    assert!(
                        Arc::ptr_eq(prev_img, &img),
                        "same quantized signature must return the exact cached Arc<RenderImage>"
                    );
                }
            }
            prev_ref = Some((sig, img));
        }
        let hit_rate = (hits as f64) / (total as f64);
        assert!(
            hit_rate >= 0.95,
            "steady-state animated plush cache hit rate must be >= 95%, got {:.1}% ({hits}/{total})",
            hit_rate * 100.0
        );
    }
}
