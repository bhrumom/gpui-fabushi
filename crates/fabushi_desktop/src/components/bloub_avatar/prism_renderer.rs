//! Desktop GPUI Cache & Renderer Bridge for Fabushi Prism 3D-SDF Rainbow & Jewel Laser Avatars.
//!
//! Provides:
//! - Process-lifetime `OnceLock` normal-sprite cache per `(PrismShapeId, quantized_res)` so 3D-SDF
//!   raymarching executes at most once per shape/bucket across the entire session.
//! - Permanent bounded 0-FPS static `Arc<RenderImage>` cache for idle sidebar/picker avatars.
//! - Bounded quantized LRU live animation cache (`MAX_PRISM_LIVE_CACHE_ENTRIES = 256`) with
//!   explicit GPU sprite-atlas eviction retirement.
//! - Permanent cached circular multi-stop rainbow/jewel swatch `Arc<RenderImage>` orbs for pickers.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use fabushi_ui_specs::avatar::prism_candy::{CandyColorId, CandyFinish, render_candy_swatch_rgba};
use fabushi_ui_specs::avatar::prism_candy_render::composite_candy_live_with_sprite;
use fabushi_ui_specs::avatar::prism_catalog::{PrismColorId, PrismFinish, PrismShapeId};
use fabushi_ui_specs::avatar::prism_motion::{PRISM_LOOP_SEC, PrismMotionInput};
use fabushi_ui_specs::avatar::prism_render::composite_prism_live_with_sprite;
use fabushi_ui_specs::avatar::prism_sdf::{PrismNormalSprite, bake_prism_normal_sprite};
use fabushi_ui_specs::avatar::prism_shader::render_prism_swatch_rgba;
use fabushi_ui_specs::contracts::avatar::AvatarMood;
use gpui::RenderImage;
use image::RgbaImage;
use parking_lot::Mutex;

use super::plush_felt::rgba_to_gpui_render_image;

const MAX_STATIC_PRISM_CACHE_ENTRIES: usize = 512;
const MAX_PRISM_LIVE_CACHE_ENTRIES: usize = 256;
const PRISM_PHASE_STEPS_PER_SEC: f64 = 12.0;
const PRISM_POWER_STEPS: f64 = 24.0;
const PRISM_GAZE_STEPS: f64 = 10.0;

#[inline]
fn quantize_sprite_res(pixel_size: u32) -> u32 {
    if pixel_size <= 56 {
        64
    } else if pixel_size <= 96 {
        84
    } else if pixel_size <= 144 {
        112
    } else {
        144
    }
}

/// Returns the cached pre-raymarched 3D-SDF normal sprite for `(shape, pixel_size)`.
pub fn cached_prism_normal_sprite(shape: PrismShapeId, pixel_size: u32) -> Arc<PrismNormalSprite> {
    static SPRITE_CACHE: OnceLock<Mutex<HashMap<(PrismShapeId, u32), Arc<PrismNormalSprite>>>> =
        OnceLock::new();
    let res = quantize_sprite_res(pixel_size);
    let cache = SPRITE_CACHE.get_or_init(|| Mutex::new(HashMap::with_capacity(64)));
    if let Some(hit) = cache.lock().get(&(shape, res)).cloned() {
        return hit;
    }
    let baked = Arc::new(bake_prism_normal_sprite(shape, res));
    let mut guard = cache.lock();
    guard
        .entry((shape, res))
        .or_insert_with(|| baked.clone())
        .clone()
}

/// Composites a live Fabushi Prism avatar RGBA frame using the cached 3D-SDF normal sprite.
pub fn composite_prism_live(input: &PrismMotionInput, pixel_size: u32) -> RgbaImage {
    let sprite = cached_prism_normal_sprite(input.shape, pixel_size);
    composite_prism_live_with_sprite(&sprite, input, pixel_size)
}

/// Composites a live Fabushi Candy Vinyl avatar RGBA frame using the shared cached 3D-SDF normal sprite.
pub fn composite_candy_live(
    input: &PrismMotionInput,
    color: CandyColorId,
    finish: CandyFinish,
    pixel_size: u32,
) -> RgbaImage {
    let sprite = cached_prism_normal_sprite(input.shape, pixel_size);
    composite_candy_live_with_sprite(&sprite, input, color, finish, pixel_size)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct StaticPrismKey {
    shape: PrismShapeId,
    color: PrismColorId,
    finish: PrismFinish,
    mood_code: u8,
    pixel_size: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct StaticCandyKey {
    shape: PrismShapeId,
    color: CandyColorId,
    finish: CandyFinish,
    mood_code: u8,
    pixel_size: u32,
}

#[inline]
fn mood_to_code(mood: AvatarMood) -> u8 {
    match mood {
        AvatarMood::Idle => 0,
        AvatarMood::Connecting => 1,
        AvatarMood::Working => 2,
        AvatarMood::Waiting => 3,
        AvatarMood::Responded => 4,
        AvatarMood::Failed => 5,
        AvatarMood::Asleep => 6,
    }
}

struct PrismLru<K: Eq + std::hash::Hash + Copy> {
    entries: HashMap<K, (Arc<RenderImage>, u64)>,
    clock: u64,
    limit: usize,
}

impl<K: Eq + std::hash::Hash + Copy> PrismLru<K> {
    fn new(limit: usize) -> Self {
        let cap = limit.max(1);
        Self {
            entries: HashMap::with_capacity(cap),
            clock: 0,
            limit: cap,
        }
    }

    fn get(&mut self, key: &K) -> Option<Arc<RenderImage>> {
        let entry = self.entries.get_mut(key)?;
        self.clock = self.clock.wrapping_add(1);
        entry.1 = self.clock;
        Some(entry.0.clone())
    }

    fn insert(&mut self, key: K, value: Arc<RenderImage>) -> Vec<Arc<RenderImage>> {
        let mut evicted = Vec::new();
        self.clock = self.clock.wrapping_add(1);
        if let Some((prev, _)) = self.entries.insert(key, (value, self.clock)) {
            evicted.push(prev);
        }
        while self.entries.len() > self.limit {
            let oldest = self
                .entries
                .iter()
                .filter(|(k, _)| **k != key)
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| *k);
            if let Some(k) = oldest {
                if let Some((old_val, _)) = self.entries.remove(&k) {
                    evicted.push(old_val);
                }
            } else {
                break;
            }
        }
        evicted
    }
}

/// Permanently caches static 0-FPS Fabushi Prism avatar `RenderImage` frames for idle rows/tiles.
pub fn cached_static_prism_render_image(
    shape: PrismShapeId,
    color: PrismColorId,
    finish: PrismFinish,
    mood: AvatarMood,
    pixel_size: u32,
) -> Arc<RenderImage> {
    static STATIC_CACHE: OnceLock<Mutex<PrismLru<StaticPrismKey>>> = OnceLock::new();
    let cache =
        STATIC_CACHE.get_or_init(|| Mutex::new(PrismLru::new(MAX_STATIC_PRISM_CACHE_ENTRIES)));
    let key = StaticPrismKey {
        shape,
        color,
        finish,
        mood_code: mood_to_code(mood),
        pixel_size,
    };
    if let Some(hit) = cache.lock().get(&key) {
        return hit;
    }
    let mut input = PrismMotionInput::calm(shape, color, 0.0).with_mood(mood);
    input.finish = finish;
    input.reduced_motion = true;
    let rgba = composite_prism_live(&input, pixel_size);
    let rendered = rgba_to_gpui_render_image(rgba);
    let evicted = cache.lock().insert(key, rendered.clone());
    crate::ui::enqueue_evicted_render_images(evicted);
    rendered
}

/// Permanently caches static 0-FPS Fabushi Candy Vinyl avatar `RenderImage` frames for idle rows/tiles.
pub fn cached_static_candy_render_image(
    shape: PrismShapeId,
    color: CandyColorId,
    finish: CandyFinish,
    mood: AvatarMood,
    pixel_size: u32,
) -> Arc<RenderImage> {
    static STATIC_CANDY_CACHE: OnceLock<Mutex<PrismLru<StaticCandyKey>>> = OnceLock::new();
    let cache = STATIC_CANDY_CACHE
        .get_or_init(|| Mutex::new(PrismLru::new(MAX_STATIC_PRISM_CACHE_ENTRIES)));
    let key = StaticCandyKey {
        shape,
        color,
        finish,
        mood_code: mood_to_code(mood),
        pixel_size,
    };
    if let Some(hit) = cache.lock().get(&key) {
        return hit;
    }
    let mut input = PrismMotionInput::calm(shape, PrismColorId::PrismRainbow, 0.0).with_mood(mood);
    input.reduced_motion = true;
    let rgba = composite_candy_live(&input, color, finish, pixel_size);
    let rendered = rgba_to_gpui_render_image(rgba);
    let evicted = cache.lock().insert(key, rendered.clone());
    crate::ui::enqueue_evicted_render_images(evicted);
    rendered
}

/// Permanently caches crisp multi-stop rainbow/jewel circular swatch orbs for desktop color pickers.
pub fn cached_prism_swatch_render_image(color: PrismColorId) -> Arc<RenderImage> {
    static SWATCH_CACHE: OnceLock<Mutex<HashMap<PrismColorId, Arc<RenderImage>>>> = OnceLock::new();
    let cache = SWATCH_CACHE.get_or_init(|| Mutex::new(HashMap::with_capacity(16)));
    if let Some(hit) = cache.lock().get(&color).cloned() {
        return hit;
    }
    let rgba = render_prism_swatch_rgba(color, 36);
    let rendered = rgba_to_gpui_render_image(rgba);
    let mut guard = cache.lock();
    guard.entry(color).or_insert_with(|| rendered.clone()).clone()
}

/// Permanently caches glossy balloon-vinyl circular swatch orbs for Candy Vinyl color pickers.
pub fn cached_candy_swatch_render_image(color: CandyColorId) -> Arc<RenderImage> {
    static CANDY_SWATCH_CACHE: OnceLock<Mutex<HashMap<CandyColorId, Arc<RenderImage>>>> =
        OnceLock::new();
    let cache = CANDY_SWATCH_CACHE.get_or_init(|| Mutex::new(HashMap::with_capacity(16)));
    if let Some(hit) = cache.lock().get(&color).cloned() {
        return hit;
    }
    let rgba = render_candy_swatch_rgba(color, 36);
    let rendered = rgba_to_gpui_render_image(rgba);
    let mut guard = cache.lock();
    guard.entry(color).or_insert_with(|| rendered.clone()).clone()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PrismLiveFrameKey {
    shape: u8,
    color: u8,
    finish: u8,
    target_pixels: u32,
    state_bits: u16,
    quantized_phase: u16,
    quantized_power: u8,
    poke_stage: u8,
    quantized_gaze_x: i8,
    quantized_gaze_y: i8,
}

fn quantize_prism_motion_input(
    input: &PrismMotionInput,
    target_pixels: u32,
) -> (PrismLiveFrameKey, PrismMotionInput) {
    let period = PRISM_LOOP_SEC;
    let max_buckets = (period * PRISM_PHASE_STEPS_PER_SEC).round().max(1.0) as u16;
    let (quantized_phase, q_time) = if input.reduced_motion || !input.time_sec.is_finite() {
        (0u16, 0.0)
    } else {
        let wrapped = input.time_sec.max(0.0).rem_euclid(period);
        let bucket = ((wrapped * PRISM_PHASE_STEPS_PER_SEC).floor() as u16) % max_buckets;
        (bucket, f64::from(bucket) / PRISM_PHASE_STEPS_PER_SEC)
    };

    let (power_active, quantized_power, q_power_t) = if input.reduced_motion
        || input.mood == AvatarMood::Asleep
    {
        (false, 0u8, None)
    } else if let Some(pt) = input.power_t.filter(|v| v.is_finite() && *v > 0.0 && *v < 1.0) {
        let bucket = (pt.clamp(0.0, 1.0) * PRISM_POWER_STEPS).round() as u8;
        let q_pt = (f64::from(bucket) / PRISM_POWER_STEPS).clamp(0.001, 0.999);
        (true, bucket, Some(q_pt))
    } else {
        (false, 0u8, None)
    };

    let (ptr_active, gx, gy, q_ptr) = if let Some((px, py)) = input.pointer_xy {
        let cx = if px.is_finite() { px.clamp(-1.0, 1.0) } else { 0.0 };
        let cy = if py.is_finite() { py.clamp(-1.0, 1.0) } else { 0.0 };
        let qx = (cx * PRISM_GAZE_STEPS).round() as i8;
        let qy = (cy * PRISM_GAZE_STEPS).round() as i8;
        (
            true,
            qx,
            qy,
            Some((f64::from(qx) / PRISM_GAZE_STEPS, f64::from(qy) / PRISM_GAZE_STEPS)),
        )
    } else {
        (false, 0i8, 0i8, None)
    };

    let act_bits: u16 = match input.activity {
        None => 0,
        Some(fabushi_ui_specs::contracts::avatar::AgentStepActivity::Searching) => 1,
        Some(fabushi_ui_specs::contracts::avatar::AgentStepActivity::Editing) => 2,
        Some(_) => 3,
    };
    let pet_side_q: u16 = if input.petting {
        if input.pet_side >= 0.0 { 2 } else { 1 }
    } else {
        0
    };
    let state_bits: u16 = u16::from(mood_to_code(input.mood))
        | (act_bits << 3)
        | (pet_side_q << 5)
        | (u16::from(ptr_active) << 7)
        | (u16::from(input.reduced_motion) << 8)
        | (u16::from(power_active) << 9);

    let key = PrismLiveFrameKey {
        shape: input.shape.index() as u8,
        color: input.color.index() as u8,
        finish: input.finish as u8,
        target_pixels,
        state_bits,
        quantized_phase,
        quantized_power,
        poke_stage: if power_active { input.poke_stage % 4 } else { 0 },
        quantized_gaze_x: gx,
        quantized_gaze_y: gy,
    };

    let mut q_in = *input;
    q_in.time_sec = q_time;
    q_in.power_t = q_power_t;
    q_in.pointer_xy = q_ptr;
    (key, q_in)
}

/// Bounded quantized LRU frame cache for animated Fabushi Prism avatars.
pub fn cached_live_prism_render_image(
    input: &PrismMotionInput,
    target_pixels: u32,
) -> (Arc<RenderImage>, Vec<Arc<RenderImage>>) {
    static PRISM_LIVE_CACHE: OnceLock<Mutex<PrismLru<PrismLiveFrameKey>>> = OnceLock::new();
    let cache =
        PRISM_LIVE_CACHE.get_or_init(|| Mutex::new(PrismLru::new(MAX_PRISM_LIVE_CACHE_ENTRIES)));
    let (key, q_in) = quantize_prism_motion_input(input, target_pixels);
    if let Some(hit) = cache.lock().get(&key) {
        return (hit, Vec::new());
    }
    let rgba = composite_prism_live(&q_in, target_pixels);
    let rendered = rgba_to_gpui_render_image(rgba);
    let evicted = cache.lock().insert(key, rendered.clone());
    (rendered, evicted)
}

/// Bounded quantized LRU frame cache for animated Fabushi Candy Vinyl avatars.
pub fn cached_live_candy_render_image(
    input: &PrismMotionInput,
    color: CandyColorId,
    finish: CandyFinish,
    target_pixels: u32,
) -> (Arc<RenderImage>, Vec<Arc<RenderImage>>) {
    static CANDY_LIVE_CACHE: OnceLock<Mutex<PrismLru<PrismLiveFrameKey>>> = OnceLock::new();
    let cache =
        CANDY_LIVE_CACHE.get_or_init(|| Mutex::new(PrismLru::new(MAX_PRISM_LIVE_CACHE_ENTRIES)));
    let (mut key, q_in) = quantize_prism_motion_input(input, target_pixels);
    key.color = color.index() as u8;
    key.finish = finish as u8;
    if let Some(hit) = cache.lock().get(&key) {
        return (hit, Vec::new());
    }
    let rgba = composite_candy_live(&q_in, color, finish, target_pixels);
    let rendered = rgba_to_gpui_render_image(rgba);
    let evicted = cache.lock().insert(key, rendered.clone());
    (rendered, evicted)
}
