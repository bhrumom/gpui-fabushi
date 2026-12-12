//! Live interactive Fabushi 2.5D Head Cases & OpenBot avatar runtime & GPUI canvas renderer.
//!
//! Renders pure-code 2.5D Head Cases avatars (12 Buddhist Sutra figures + 18 Crew &《山海经》)
//! as the primary live avatar engine, alongside flat `BloubBotEngine` and custom photo support:
//! - Persistent per-instance `AgentAvatarController`, `PlushFeltRenderer`, and `BloubBotEngine`
//! - 0-FPS idle static caching (`cached_static_head_case_render_image`) when stationary
//! - Quantized LRU frame cache + GPU sprite-atlas-safe 2-slot frame ring buffer
//!   (`current_image` / `retired_image`) with explicit deferred `Window::drop_image` retirement
//! - Smooth pointer gaze tracking (`yaw`/`pitch` head turns), hover reactions (`HOVER_FACES` +
//!   enclosing parent hover groups), click-to-trigger signature power animation (`2.8s`), and
//!   full mood support (`Thinking`, `Working`, `Waiting`, `Responded`, `Failed`, `Asleep`)
//! - Live 60fps `Working3Balls` hopping plush felt badge (`960ms` cycle, `0/130/260ms` stagger)

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use fabushi_ui_specs::avatar::head_cases::{
    HEAD_CASE_POWER_DURATION_SEC, HeadCaseId, HeadCaseMotionInput, head_case_emote_envelope,
    head_case_power_envelope,
};
use fabushi_ui_specs::avatar::prism_candy::{CandyColorId, CandyFinish};
use fabushi_ui_specs::avatar::prism_catalog::{PrismColorId, PrismFinish, PrismShapeId};
use fabushi_ui_specs::avatar::prism_motion::{PRISM_POWER_DURATION_SEC, PrismMotionInput};
use fabushi_ui_specs::contracts::avatar::{
    AvatarMood, AvatarStyle, BloubExpression, BloubShape, PlushState, bloub_avatar_profile,
    fnv1a_utf16_32,
};
use gpui::{
    AnyWindowHandle, App, AppContext, AsyncApp, Bounds, Corners, DispatchPhase, Div, EntityId,
    HitboxBehavior, InteractiveElement, MouseButton, MouseMoveEvent, ObjectFit, ParentElement,
    Pixels, RenderImage, Styled, StyledImage, Window, canvas, div, fill, img, point, px, rgb, size,
};
use parking_lot::Mutex;

use super::bot_engine::{BloubBotEngine, PointerKind, paint_flat_bloub};
use super::clusters_and_editor::{
    AVATAR_BREATHE_PERIOD_SEC, AVATAR_FPS, AgentAvatarController, AgentAvatarProps,
    AgentAvatarResolvedState, BACKGROUND_AVATAR_FPS, SidebarPlushRingKind,
    WORKING_BADGE_BALL_SIZE_PX, WORKING_BADGE_HEIGHT_PX, WORKING_BADGE_WIDTH_PX,
    WorkingBadgeLayoutSnapshot, cached_custom_url_render_image, cached_ui_felt_webp_shared,
    compute_working_badge_layout,
};
use super::head_cases_renderer::composite_head_case_live;
use super::plush_felt::{
    PlushCharacterId, PlushFeltRenderer, bloub_shape_to_engine,
    cached_static_head_case_render_image, plush_pixels, rgba_to_gpui_render_image,
    small_size_eye_scale,
};
use super::prism_renderer::{
    cached_live_candy_render_image, cached_live_prism_render_image,
    cached_static_candy_render_image, cached_static_prism_render_image,
};
use super::silhouettes::DEFAULT_PAPER;

/// Duration after hover-leave, pointer-move, or state/expression change during which the live
/// avatar continues animating so smooth morphs, shakes, and decor exits complete cleanly before
/// settling to 0 FPS.
const MORPH_SETTLE_SEC: f64 = 0.85;
const HEAD_CASE_INTERACTIVE_FPS: u32 = 24;
const HEAD_CASE_WORKING_FPS: u32 = 20;
const MAX_HEAD_CASE_LIVE_CACHE_ENTRIES: usize = 256;
const HEAD_CASE_PHASE_STEPS_PER_SEC: f64 = 12.0;
const HEAD_CASE_DEFAULT_LOOP_SEC: f64 = 7.2;
const HEAD_CASE_EMOTE_STEPS: f64 = 12.0;
const HEAD_CASE_POWER_STEPS: f64 = 24.0;
const HEAD_CASE_GAZE_STEPS: f64 = 12.0;
const POINTER_GAZE_DEADZONE: f64 = 0.025;
const POINTER_GAZE_THROTTLE_SEC: f64 = 0.040;
const POINTER_INTERACT_RADIUS_MIN_PX: f32 = 160.0;
const POINTER_INTERACT_RADIUS_MAX_PX: f32 = 260.0;
const POINTER_INTERACT_RADIUS_MULT: f32 = 3.5;
const MAX_LIVE_AVATAR_INSTANCES: usize = 512;
const STALE_LIVE_AVATAR_TTL_SEC: f64 = 60.0;
/// If no live avatar has painted for longer than this gap (e.g. window was backgrounded or
/// completely idle at 0 FPS), defer staleness pruning for `RESUME_PRUNE_GRACE_SEC` so all
/// currently visible avatars get to refresh `last_seen_sec` on the resume frame.
const IDLE_GAP_RESET_SEC: f64 = 5.0;
const RESUME_PRUNE_GRACE_SEC: f64 = 5.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ThrottledViewTick {
    generation: u64,
    interval_ms: u64,
}

static AVATAR_CLOCK_EPOCH: OnceLock<Instant> = OnceLock::new();
static THROTTLED_VIEW_TICKS: OnceLock<
    Mutex<HashMap<(AnyWindowHandle, EntityId), ThrottledViewTick>>,
> = OnceLock::new();
static NEXT_THROTTLED_TICK_GEN: AtomicU64 = AtomicU64::new(1);

#[inline]
fn throttled_frame_interval_ms(target_fps: u32) -> u64 {
    let fps = target_fps.clamp(1, 30);
    (1000 / u64::from(fps)).max(33)
}

fn register_throttled_tick<K: Eq + std::hash::Hash>(
    ticks: &mut HashMap<K, ThrottledViewTick>,
    key: K,
    interval_ms: u64,
) -> Option<u64> {
    if let Some(existing) = ticks.get(&key) {
        if existing.interval_ms <= interval_ms {
            return None;
        }
    }
    let generation = NEXT_THROTTLED_TICK_GEN.fetch_add(1, Ordering::Relaxed);
    ticks.insert(
        key,
        ThrottledViewTick {
            generation,
            interval_ms,
        },
    );
    Some(generation)
}

fn consume_throttled_tick<K: Eq + std::hash::Hash>(
    ticks: &mut HashMap<K, ThrottledViewTick>,
    key: &K,
    generation: u64,
) -> bool {
    match ticks.get(key) {
        Some(existing) if existing.generation == generation => {
            ticks.remove(key);
            true
        }
        _ => false,
    }
}

/// Schedules at most one delayed view notification for an explicit `(window, view_id)` at
/// `target_fps`, safe to invoke from both paint callbacks and input event handlers (avoids
/// calling `window.current_view()` outside `Window::draw()`).
pub(crate) fn schedule_throttled_view_frame(
    window: &Window,
    view_id: EntityId,
    cx: &mut App,
    target_fps: u32,
) {
    if !window.is_window_active() {
        return;
    }
    let win_handle = window.window_handle();
    let interval_ms = throttled_frame_interval_ms(target_fps);
    let key = (win_handle, view_id);
    let scheduled = THROTTLED_VIEW_TICKS.get_or_init(|| Mutex::new(HashMap::new()));
    let Some(generation) = register_throttled_tick(&mut scheduled.lock(), key, interval_ms) else {
        return;
    };
    cx.spawn(async move |app: &mut AsyncApp| {
        app.background_executor()
            .timer(Duration::from_millis(interval_ms))
            .await;
        let should_fire = THROTTLED_VIEW_TICKS
            .get()
            .map(|map| consume_throttled_tick(&mut map.lock(), &key, generation))
            .unwrap_or(false);
        if !should_fire {
            return;
        }
        let _ = app.update_window(win_handle, |_, win, cx| {
            if win.is_window_active() {
                cx.notify(view_id);
            }
        });
    })
    .detach();
}

/// Schedules at most one delayed view notification per `(window, view)` at `target_fps`,
/// avoiding 120Hz ProMotion full-window redraws and immediately halting ticks when unfocused.
///
/// Captures `window.current_view()` synchronously during paint and notifies that `EntityId`
/// inside `app.update_window(...)` instead of calling `win.request_animation_frame()`
/// asynchronously: GPUI 0.2.2's `Window::request_animation_frame()` unconditionally calls
/// `self.current_view()`, which panics (and aborts in release builds) outside `Window::draw()`.
pub(crate) fn schedule_throttled_window_frame(window: &Window, cx: &mut App, target_fps: u32) {
    if !window.is_window_active() {
        return;
    }
    let view_id = window.current_view();
    schedule_throttled_view_frame(window, view_id, cx, target_fps);
}

#[inline]
fn pointer_gaze_anim_active(
    follow_pointer: bool,
    last_pointer_move_sec: f64,
    now_sec: f64,
) -> bool {
    follow_pointer
        && last_pointer_move_sec.is_finite()
        && (now_sec - last_pointer_move_sec) <= MORPH_SETTLE_SEC
}

#[inline]
fn power_anim_active(
    power_start_sec: f64,
    now_sec: f64,
    reduced_motion: bool,
    window_focused: bool,
) -> bool {
    let elapsed = now_sec - power_start_sec;
    !reduced_motion
        && window_focused
        && elapsed.is_finite()
        && elapsed >= 0.0
        && elapsed < HEAD_CASE_POWER_DURATION_SEC
}

/// Returns whether a 2.5D Head Cases live avatar should actively tick frames.
///
/// Idle `follow_pointer` avatars settle strictly to 0 FPS / 0% CPU static frames once
/// `!resolved_animated && !settling && !interacting && !pointer_anim_active && !power_active`.
#[inline]
fn head_case_should_animate(
    resolved_animated: bool,
    settling: bool,
    interacting: bool,
    pointer_anim_active: bool,
    power_active: bool,
    reduced_motion: bool,
    window_focused: bool,
) -> bool {
    !reduced_motion
        && window_focused
        && (resolved_animated || settling || interacting || pointer_anim_active || power_active)
}

#[inline]
fn pointer_interact_radius_px(avatar_width_px: f32, avatar_height_px: f32) -> f32 {
    let dim = avatar_width_px.max(avatar_height_px).max(32.0);
    (dim * POINTER_INTERACT_RADIUS_MULT)
        .clamp(POINTER_INTERACT_RADIUS_MIN_PX, POINTER_INTERACT_RADIUS_MAX_PX)
}

/// Evaluates a pointer-move event against a `follow_pointer` avatar's proximity radius,
/// displacement deadzone (`0.025`), and temporal throttle (`40ms` / ≤25 Hz).
///
/// Returns `true` only when a coalesced view redraw should be scheduled.
#[allow(clippy::too_many_arguments)]
fn evaluate_pointer_move_update(
    direct_hovered: &mut bool,
    pointer_gaze: &mut Option<(f64, f64)>,
    last_pointer_move_sec: &mut f64,
    morph_settle_until_sec: &mut f64,
    is_over: bool,
    avatar_center_x: f32,
    avatar_center_y: f32,
    avatar_width: f32,
    avatar_height: f32,
    mouse_x: f32,
    mouse_y: f32,
    now_sec: f64,
) -> bool {
    let dx = mouse_x - avatar_center_x;
    let dy = mouse_y - avatar_center_y;
    let radius = pointer_interact_radius_px(avatar_width, avatar_height);
    let in_range = is_over || (dx * dx + dy * dy) <= radius * radius;

    if !in_range {
        let mut needs_schedule = false;
        if *direct_hovered {
            *direct_hovered = false;
            *morph_settle_until_sec = morph_settle_until_sec.max(now_sec + MORPH_SETTLE_SEC);
            needs_schedule = true;
        }
        if pointer_gaze.take().is_some() {
            *morph_settle_until_sec = morph_settle_until_sec.max(now_sec + MORPH_SETTLE_SEC);
            needs_schedule = true;
        }
        return needs_schedule;
    }

    let mut hover_changed = false;
    if *direct_hovered != is_over {
        *direct_hovered = is_over;
        hover_changed = true;
    }

    let nx = f64::from((dx / radius).clamp(-1.0, 1.0));
    let ny = f64::from((dy / radius).clamp(-1.0, 1.0));
    let changed_gaze = match *pointer_gaze {
        Some((ox, oy)) => {
            (ox - nx).abs() > POINTER_GAZE_DEADZONE || (oy - ny).abs() > POINTER_GAZE_DEADZONE
        }
        None => true,
    };
    let throttle_ok = !last_pointer_move_sec.is_finite()
        || (now_sec - *last_pointer_move_sec) >= POINTER_GAZE_THROTTLE_SEC;

    if changed_gaze && (hover_changed || throttle_ok) {
        *pointer_gaze = Some((nx, ny));
        *last_pointer_move_sec = now_sec;
        *morph_settle_until_sec = morph_settle_until_sec.max(now_sec + MORPH_SETTLE_SEC);
        return true;
    }
    if hover_changed {
        *morph_settle_until_sec = morph_settle_until_sec.max(now_sec + MORPH_SETTLE_SEC);
        return true;
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct HeadCaseLiveFrameKey {
    head_case_id: u8,
    target_pixels: u32,
    state_bits: u16,
    quantized_phase: u16,
    quantized_power: u8,
    quantized_gaze_x: i8,
    quantized_gaze_y: i8,
}

struct HeadCaseLiveLruCache {
    entries: HashMap<HeadCaseLiveFrameKey, (Arc<RenderImage>, u64)>,
    clock: u64,
    limit: usize,
}

impl HeadCaseLiveLruCache {
    fn new(limit: usize) -> Self {
        let cap = limit.max(1);
        Self {
            entries: HashMap::with_capacity(cap),
            clock: 0,
            limit: cap,
        }
    }

    fn get(&mut self, key: &HeadCaseLiveFrameKey) -> Option<Arc<RenderImage>> {
        let entry = self.entries.get_mut(key)?;
        self.clock = self.clock.wrapping_add(1);
        entry.1 = self.clock;
        Some(entry.0.clone())
    }

    fn insert(
        &mut self,
        key: HeadCaseLiveFrameKey,
        value: Arc<RenderImage>,
    ) -> Vec<Arc<RenderImage>> {
        let mut evicted = Vec::new();
        self.clock = self.clock.wrapping_add(1);
        if let Some((prev, _)) = self.entries.insert(key, (value, self.clock)) {
            evicted.push(prev);
        }
        while self.entries.len() > self.limit {
            let oldest_key = self
                .entries
                .iter()
                .filter(|(k, _)| **k != key)
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| *k);
            if let Some(k) = oldest_key {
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

#[inline]
fn head_case_thinking_emote_k(anim_t: f64) -> f64 {
    let period = HEAD_CASE_DEFAULT_LOOP_SEC;
    let max_phase_buckets = (period * HEAD_CASE_PHASE_STEPS_PER_SEC)
        .round()
        .max(1.0) as u16;
    let wrapped = if anim_t.is_finite() {
        anim_t.max(0.0).rem_euclid(period)
    } else {
        0.0
    };
    let bucket = ((wrapped * HEAD_CASE_PHASE_STEPS_PER_SEC).floor() as u16) % max_phase_buckets;
    let q_phase_t = f64::from(bucket) / HEAD_CASE_PHASE_STEPS_PER_SEC;
    0.16 + 0.14 * ((std::f64::consts::TAU * q_phase_t / period).sin().max(0.0))
}

fn quantize_head_case_motion_input(
    input: &HeadCaseMotionInput,
    target_pixels: u32,
) -> (HeadCaseLiveFrameKey, HeadCaseMotionInput) {
    let period = HEAD_CASE_DEFAULT_LOOP_SEC;
    let max_phase_buckets = (period * HEAD_CASE_PHASE_STEPS_PER_SEC)
        .round()
        .max(1.0) as u16;
    let (quantized_phase, q_time_sec) = if input.reduced_motion || !input.time_sec.is_finite() {
        (0u16, 0.0)
    } else {
        let wrapped = input.time_sec.max(0.0).rem_euclid(period);
        let bucket = ((wrapped * HEAD_CASE_PHASE_STEPS_PER_SEC).floor() as u16) % max_phase_buckets;
        (bucket, f64::from(bucket) / HEAD_CASE_PHASE_STEPS_PER_SEC)
    };

    let (power_active_flag, quantized_power, q_power_t, q_emote_k) =
        if input.reduced_motion || input.asleep {
            (false, 0u8, None, 0.0)
        } else if let Some(pt) = input.power_t.filter(|v| v.is_finite() && *v > 0.0 && *v < 1.0) {
            let bucket = (pt.clamp(0.0, 1.0) * HEAD_CASE_POWER_STEPS).round() as u8;
            let q_pt = (f64::from(bucket) / HEAD_CASE_POWER_STEPS).clamp(0.001, 0.999);
            (true, bucket, Some(q_pt), head_case_power_envelope(q_pt))
        } else if input.emote_k.is_finite() && input.emote_k > 0.0 {
            let clamped = input.emote_k.clamp(0.0, 1.0);
            let bucket = (clamped * HEAD_CASE_EMOTE_STEPS).round() as u8;
            (false, bucket, None, f64::from(bucket) / HEAD_CASE_EMOTE_STEPS)
        } else {
            (false, 0u8, None, 0.0)
        };

    let (pointer_active, quantized_gaze_x, quantized_gaze_y, q_pointer_xy) =
        if let Some((px, py)) = input.pointer_xy {
            let cx = if px.is_finite() {
                px.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            let cy = if py.is_finite() {
                py.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            let qx = (cx * HEAD_CASE_GAZE_STEPS).round() as i8;
            let qy = (cy * HEAD_CASE_GAZE_STEPS).round() as i8;
            (
                true,
                qx,
                qy,
                Some((
                    f64::from(qx) / HEAD_CASE_GAZE_STEPS,
                    f64::from(qy) / HEAD_CASE_GAZE_STEPS,
                )),
            )
        } else {
            (false, 0i8, 0i8, None)
        };

    let state_bits: u16 = u16::from(input.is_hero)
        | (u16::from(input.asleep) << 1)
        | (u16::from(input.thinking) << 2)
        | (u16::from(input.working) << 3)
        | (u16::from(input.waiting) << 4)
        | (u16::from(input.responded) << 5)
        | (u16::from(input.failed) << 6)
        | (u16::from(pointer_active) << 7)
        | (u16::from(input.reduced_motion) << 8)
        | (u16::from(power_active_flag) << 9);

    let key = HeadCaseLiveFrameKey {
        head_case_id: input.id.index() as u8,
        target_pixels,
        state_bits,
        quantized_phase,
        quantized_power,
        quantized_gaze_x,
        quantized_gaze_y,
    };

    let mut quantized_input = *input;
    quantized_input.time_sec = q_time_sec;
    quantized_input.power_t = q_power_t;
    quantized_input.emote_k = q_emote_k;
    quantized_input.pointer_xy = q_pointer_xy;

    (key, quantized_input)
}

fn cached_live_head_case_render_image_with_status(
    input: &HeadCaseMotionInput,
    target_pixels: u32,
) -> (Arc<RenderImage>, Vec<Arc<RenderImage>>, bool) {
    static HC_LIVE_CACHE: OnceLock<Mutex<HeadCaseLiveLruCache>> = OnceLock::new();
    let cache = HC_LIVE_CACHE.get_or_init(|| {
        Mutex::new(HeadCaseLiveLruCache::new(MAX_HEAD_CASE_LIVE_CACHE_ENTRIES))
    });
    let (key, q_input) = quantize_head_case_motion_input(input, target_pixels);
    if let Some(hit) = cache.lock().get(&key) {
        return (hit, Vec::new(), true);
    }
    let rgba = composite_head_case_live(&q_input, target_pixels, 1.0, true);
    let rendered = rgba_to_gpui_render_image(rgba);
    let evicted = cache.lock().insert(key, rendered.clone());
    (rendered, evicted, false)
}

fn cached_live_head_case_render_image(
    input: &HeadCaseMotionInput,
    target_pixels: u32,
) -> (Arc<RenderImage>, Vec<Arc<RenderImage>>) {
    let (img, evicted, _) = cached_live_head_case_render_image_with_status(input, target_pixels);
    (img, evicted)
}

#[inline]
fn clock_epoch() -> Instant {
    *AVATAR_CLOCK_EPOCH.get_or_init(Instant::now)
}

/// Monotonic wall clock in seconds for avatar motion & smooth transitions.
pub fn avatar_clock_sec() -> f64 {
    Instant::now()
        .saturating_duration_since(clock_epoch())
        .as_secs_f64()
}

/// Monotonic wall clock in milliseconds for working-face cycles, activity holds, and badge hops.
pub fn avatar_clock_ms() -> u64 {
    Instant::now()
        .saturating_duration_since(clock_epoch())
        .as_millis() as u64
}

/// Specification for rendering a live interactive Fabushi Prism / Candy Vinyl / Head Cases / OpenBot avatar.
#[derive(Debug, Clone)]
pub struct LiveAvatarSpec {
    pub instance_key: String,
    pub hover_group_key: Option<String>,
    pub props: AgentAvatarProps,
    pub character: Option<PlushCharacterId>,
    pub head_case: Option<HeadCaseId>,
    pub prism: Option<(PrismShapeId, PrismColorId)>,
    pub candy: Option<(PrismShapeId, CandyColorId)>,
}

impl LiveAvatarSpec {
    pub fn new(instance_key: impl Into<String>, props: AgentAvatarProps) -> Self {
        let head_case = props.head_case_override;
        let prism = props.prism_override;
        let candy = props.candy_override;
        Self {
            instance_key: instance_key.into(),
            hover_group_key: None,
            props,
            character: None,
            head_case,
            prism,
            candy,
        }
    }

    pub fn with_hover_group(mut self, group_key: impl Into<String>) -> Self {
        self.hover_group_key = Some(group_key.into());
        self
    }

    pub fn with_optional_hover_group(mut self, group_key: Option<String>) -> Self {
        self.hover_group_key = group_key.filter(|k| !k.trim().is_empty());
        self
    }

    pub fn with_character(mut self, character: Option<PlushCharacterId>) -> Self {
        self.character = character;
        self
    }

    pub fn with_head_case(mut self, head_case: Option<HeadCaseId>) -> Self {
        self.head_case = head_case;
        self
    }

    pub fn with_prism(mut self, prism: Option<(PrismShapeId, PrismColorId)>) -> Self {
        self.prism = prism;
        self
    }

    pub fn with_candy(mut self, candy: Option<(PrismShapeId, CandyColorId)>) -> Self {
        self.candy = candy;
        self
    }
}

fn resolve_live_head_case(spec: &LiveAvatarSpec) -> HeadCaseId {
    if let Some(hc) = spec.head_case.or(spec.props.head_case_override) {
        return hc;
    }
    if let Some(ch) = spec.character {
        return HeadCaseId::from_plush_character(ch);
    }
    if let Some(shape) = spec.props.shape_override {
        return HeadCaseId::from_bloub_shape(shape);
    }
    HeadCaseId::from_seed(&spec.props.seed)
}

struct LiveAvatarRuntime {
    seed: String,
    controller: AgentAvatarController,
    plush: Option<PlushFeltRenderer>,
    flat: Option<BloubBotEngine>,
    direct_hovered: bool,
    pointer_gaze: Option<(f64, f64)>,
    last_pointer_move_sec: f64,
    last_state: Option<PlushState>,
    last_expression: Option<BloubExpression>,
    last_shape: Option<BloubShape>,
    last_color: Option<String>,
    last_character: Option<PlushCharacterId>,
    last_prism: Option<(PrismShapeId, PrismColorId)>,
    last_candy: Option<(PrismShapeId, CandyColorId)>,
    morph_settle_until_sec: f64,
    last_frame_sec: f64,
    last_seen_sec: f64,
    /// Pixel dimension of `current_image` so settled frames can be reused at 0% CPU.
    current_image_pixels: u32,
    /// Dynamic animated frame painted in the current/most recent frame (owned by this runtime,
    /// NEVER a shared static cache entry).
    current_image: Option<Arc<RenderImage>>,
    /// Dynamic animated frame from the previous frame, safely dropped via `window.drop_image`
    /// once superseded so GPUI's GPU sprite atlas never leaks.
    retired_image: Option<Arc<RenderImage>>,
    /// Timestamp when the hover emote pulse began (`NEG_INFINITY` when idle).
    hover_emote_start_sec: f64,
    /// Timestamp when a click-triggered signature power / poke animation began.
    power_start_sec: f64,
    /// Consecutive click stage (`1` = bounce, `2` = spin+confetti, `3` = double spin, `4` = dizzy).
    poke_stage: u8,
    /// Timestamp of the last click poke to advance `poke_stage` within 1.8s.
    last_poke_sec: f64,
    /// Exponentially smoothed normalized pointer coordinates for silky 2.5D head yaw/pitch turns.
    smooth_pointer: (f64, f64),
    /// Most recent GPUI view `EntityId` captured during `Window::draw()` so click handlers can
    /// schedule throttled frames safely without calling `window.current_view()` outside paint.
    last_view_id: Option<EntityId>,
    /// Whether the most recently painted frame was actively animating (false when settled at 0 FPS).
    last_is_animating: bool,
}

impl LiveAvatarRuntime {
    fn new(seed: &str, now_sec: f64) -> Self {
        Self {
            seed: seed.to_string(),
            controller: AgentAvatarController::new(seed),
            plush: None,
            flat: None,
            direct_hovered: false,
            pointer_gaze: None,
            last_pointer_move_sec: f64::NEG_INFINITY,
            last_state: None,
            last_expression: None,
            last_shape: None,
            last_color: None,
            last_character: None,
            last_prism: None,
            last_candy: None,
            morph_settle_until_sec: 0.0,
            last_frame_sec: f64::NEG_INFINITY,
            last_seen_sec: now_sec,
            current_image_pixels: 0,
            current_image: None,
            retired_image: None,
            hover_emote_start_sec: f64::NEG_INFINITY,
            power_start_sec: f64::NEG_INFINITY,
            poke_stage: 0,
            last_poke_sec: f64::NEG_INFINITY,
            smooth_pointer: (0.0, 0.0),
            last_view_id: None,
            last_is_animating: false,
        }
    }

    fn take_owned_images(&mut self, out: &mut Vec<Arc<RenderImage>>) {
        if let Some(img) = self.retired_image.take() {
            if Arc::strong_count(&img) <= 1 {
                out.push(img);
            }
        }
        if let Some(img) = self.current_image.take() {
            if Arc::strong_count(&img) <= 1 {
                out.push(img);
            }
        }
        self.current_image_pixels = 0;
    }
}

#[derive(Default)]
struct LiveAvatarRegistry {
    instances: HashMap<String, LiveAvatarRuntime>,
    group_hovers: HashMap<String, bool>,
    pending_drop_images: Vec<Arc<RenderImage>>,
    last_prune_sec: f64,
    last_paint_sec: f64,
    prune_grace_until_sec: f64,
}

impl LiveAvatarRegistry {
    fn is_group_hovered(&self, group_key: &str) -> bool {
        self.group_hovers.get(group_key).copied().unwrap_or(false)
    }

    fn set_group_hover(&mut self, group_key: &str, hovered: bool) -> bool {
        let prev = self.is_group_hovered(group_key);
        if prev == hovered {
            return false;
        }
        if hovered {
            self.group_hovers.insert(group_key.to_string(), true);
        } else {
            self.group_hovers.remove(group_key);
        }
        true
    }

    fn maybe_prune(&mut self, now_sec: f64) {
        if self.last_paint_sec > 0.0 && (now_sec - self.last_paint_sec) > IDLE_GAP_RESET_SEC {
            // Window just resumed after being backgrounded or static-idle: grant every visible
            // avatar a grace window to refresh `last_seen_sec` before pruning off-screen entries.
            self.prune_grace_until_sec = now_sec + RESUME_PRUNE_GRACE_SEC;
            self.last_prune_sec = now_sec;
            self.last_paint_sec = now_sec;
            return;
        }
        self.last_paint_sec = now_sec;
        if now_sec < self.prune_grace_until_sec {
            return;
        }
        if self.instances.len() <= MAX_LIVE_AVATAR_INSTANCES
            && (now_sec - self.last_prune_sec) < 15.0
        {
            return;
        }
        self.last_prune_sec = now_sec;
        let stale_keys: Vec<String> = self
            .instances
            .iter()
            .filter(|(_, rt)| {
                !rt.direct_hovered && (now_sec - rt.last_seen_sec) > STALE_LIVE_AVATAR_TTL_SEC
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in stale_keys {
            if let Some(mut rt) = self.instances.remove(&key) {
                rt.take_owned_images(&mut self.pending_drop_images);
            }
        }
        if self.instances.len() > MAX_LIVE_AVATAR_INSTANCES {
            let mut by_age: Vec<(String, f64)> = self
                .instances
                .iter()
                .map(|(k, rt)| (k.clone(), rt.last_seen_sec))
                .collect();
            by_age.sort_by(|a, b| a.1.total_cmp(&b.1));
            let remove_count = self.instances.len() - MAX_LIVE_AVATAR_INSTANCES;
            for (key, _) in by_age.into_iter().take(remove_count) {
                if let Some(mut rt) = self.instances.remove(&key) {
                    rt.take_owned_images(&mut self.pending_drop_images);
                }
            }
        }
    }

    fn drain_pending_drops(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.pending_drop_images)
    }
}

static LIVE_AVATAR_REGISTRY: OnceLock<Mutex<LiveAvatarRegistry>> = OnceLock::new();

fn registry() -> &'static Mutex<LiveAvatarRegistry> {
    LIVE_AVATAR_REGISTRY.get_or_init(|| Mutex::new(LiveAvatarRegistry::default()))
}

/// Triggers the click signature power / Prism poke animation on `instance_key` at an explicit
/// timestamp (primarily for deterministic tests; UI callers use [`trigger_live_avatar_power`]).
pub fn trigger_live_avatar_power_at(instance_key: &str, now_sec: f64) -> Option<EntityId> {
    if instance_key.trim().is_empty() || !now_sec.is_finite() {
        return None;
    }
    let mut reg = registry().lock();
    let rt = reg
        .instances
        .entry(instance_key.to_string())
        .or_insert_with(|| LiveAvatarRuntime::new(instance_key, now_sec));
    if rt.last_poke_sec.is_finite() && (now_sec - rt.last_poke_sec).abs() < 1.85 {
        rt.poke_stage = (rt.poke_stage % 4) + 1;
    } else {
        rt.poke_stage = 1;
    }
    rt.last_poke_sec = now_sec;
    rt.power_start_sec = now_sec;
    rt.last_seen_sec = now_sec;
    rt.morph_settle_until_sec = rt
        .morph_settle_until_sec
        .max(now_sec + HEAD_CASE_POWER_DURATION_SEC + 0.12);
    rt.last_view_id
}

/// Triggers the 2.8s Head Cases signature power animation on `instance_key` (e.g. on click or
/// when selecting a new character in Studio / Inspector).
pub fn trigger_live_avatar_power(instance_key: &str) {
    let _ = trigger_live_avatar_power_at(instance_key, avatar_clock_sec());
}

/// Updates the shared parent hover-group state (OpenBot `HOVER_GROUP` semantics).
///
/// Returns `true` if the hover state changed (callers should call `cx.notify()` on `true`).
pub fn set_live_avatar_group_hover(group_key: &str, hovered: bool) -> bool {
    if group_key.trim().is_empty() {
        return false;
    }
    registry().lock().set_group_hover(group_key, hovered)
}

/// Returns whether a parent hover group is currently hovered.
pub fn is_live_avatar_group_hovered(group_key: &str) -> bool {
    if group_key.trim().is_empty() {
        return false;
    }
    registry().lock().is_group_hovered(group_key)
}

/// Returns whether the live avatar runtime for `instance_key` was actively animating on its last
/// painted frame (`false` once settled to a 0 FPS static frame or unknown).
pub fn is_live_avatar_animating(instance_key: &str) -> bool {
    if instance_key.trim().is_empty() {
        return false;
    }
    registry()
        .lock()
        .instances
        .get(instance_key)
        .is_some_and(|rt| rt.last_is_animating)
}

/// Inspects a live avatar's resolved state at explicit `(now_sec, now_ms)` (primarily for tests
/// and diagnostics).
#[derive(Debug, Clone, PartialEq)]
pub struct LiveAvatarStepReport {
    pub interacting: bool,
    pub resolved: AgentAvatarResolvedState,
    pub settling: bool,
    pub is_animating: bool,
    pub plush_state: PlushState,
    pub expression: BloubExpression,
    pub busy_dots: usize,
    pub has_notif_ball: bool,
    pub sleep_zs: usize,
    pub shake_deg: f64,
    pub gaze_yaw: f64,
    pub gaze_pitch: f64,
}

fn step_runtime_controller(
    rt: &mut LiveAvatarRuntime,
    props: &AgentAvatarProps,
    interacting: bool,
    now_ms: u64,
) -> (AgentAvatarResolvedState, bool) {
    let seed = if props.seed.trim().is_empty() {
        "agent"
    } else {
        props.seed.as_str()
    };
    if rt.seed != seed {
        rt.seed = seed.to_string();
        rt.controller = AgentAvatarController::new(seed);
    }
    let profile = bloub_avatar_profile(seed, props.hue, props.color.as_deref());
    let resting = props.expression_override.unwrap_or(profile.expression);
    let prev_interacting = rt.controller.interacting;

    rt.controller.sync_url(props.avatar_url.as_deref());
    rt.controller.sync_activity(props.activity, now_ms);
    rt.controller.set_interacting(interacting, resting);

    if props.working_faces && props.mood == AvatarMood::Working && !props.reduced_motion {
        rt.controller.tick_working_faces(seed, now_ms, false);
    }

    let resolved = rt.controller.resolve(props);
    (resolved, prev_interacting != interacting)
}

fn sync_plush_renderer(
    rt: &mut LiveAvatarRuntime,
    props: &AgentAvatarProps,
    resolved: &AgentAvatarResolvedState,
    character: Option<PlushCharacterId>,
    interacting: bool,
    interacting_changed: bool,
    now_sec: f64,
    base_size: f32,
    window_focused: bool,
) -> (bool, bool) {
    let anim_t = now_sec + resolved.initial_phase;
    let eff_eye_scale = small_size_eye_scale(base_size).max(
        if props.eye_scale.is_finite() && props.eye_scale > 0.0 {
            props.eye_scale
        } else {
            1.0
        },
    );
    let use_character_resting_face = character.is_some()
        && !interacting
        && props.expression_override.is_none()
        && !resolved.busy
        && props.mood == AvatarMood::Idle;

    let mut changed = interacting_changed;

    if rt.plush.is_none() {
        let mut renderer = if let Some(ch) = character {
            let mut r = PlushFeltRenderer::for_character(ch, resolved.plush_state);
            if !use_character_resting_face {
                r.set_expression(resolved.expression);
            }
            r
        } else {
            PlushFeltRenderer::new(
                bloub_shape_to_engine(resolved.shape),
                &resolved.color,
                resolved.expression,
                resolved.plush_state,
            )
        };
        renderer.set_transition(props.transition);
        renderer.set_eye_scale(eff_eye_scale);
        rt.plush = Some(renderer);
        rt.last_character = character;
        rt.last_shape = Some(resolved.shape);
        rt.last_color = Some(resolved.color.clone());
        rt.last_state = Some(resolved.plush_state);
        rt.last_expression = if use_character_resting_face {
            None
        } else {
            Some(resolved.expression)
        };
        if resolved.plush_state == PlushState::Failed && !props.reduced_motion {
            if let Some(ref mut r) = rt.plush {
                r.set_state(PlushState::Idle, anim_t);
                r.set_state(PlushState::Failed, anim_t);
            }
            changed = true;
        }
    } else if let Some(ref mut renderer) = rt.plush {
        renderer.set_transition(props.transition);
        renderer.set_eye_scale(eff_eye_scale);

        if rt.last_character != character {
            if let Some(ch) = character {
                renderer.set_character(Some(ch), anim_t);
            } else {
                renderer.set_shape(bloub_shape_to_engine(resolved.shape), anim_t);
                renderer.set_color(&resolved.color, anim_t);
            }
            rt.last_character = character;
            rt.last_shape = Some(resolved.shape);
            rt.last_color = Some(resolved.color.clone());
            changed = true;
        } else if character.is_none() {
            if rt.last_shape != Some(resolved.shape) {
                renderer.set_shape(bloub_shape_to_engine(resolved.shape), anim_t);
                rt.last_shape = Some(resolved.shape);
                changed = true;
            }
            if rt.last_color.as_deref() != Some(resolved.color.as_str()) {
                renderer.set_color(&resolved.color, anim_t);
                rt.last_color = Some(resolved.color.clone());
                changed = true;
            }
        }

        if rt.last_state != Some(resolved.plush_state) {
            renderer.set_state(resolved.plush_state, anim_t);
            rt.last_state = Some(resolved.plush_state);
            changed = true;
        }

        if use_character_resting_face {
            if rt.last_expression.is_some() {
                renderer.clear_expression_override_at(anim_t);
                rt.last_expression = None;
                changed = true;
            }
        } else if rt.last_expression != Some(resolved.expression) {
            renderer.set_expression_at(resolved.expression, anim_t);
            rt.last_expression = Some(resolved.expression);
            changed = true;
        }
    }

    if let Some(ref mut renderer) = rt.plush {
        if props.follow_pointer && !props.reduced_motion && window_focused {
            renderer.set_pointer_gaze(rt.pointer_gaze);
        } else {
            renderer.set_pointer_gaze(None);
        }
    }

    if changed && !props.reduced_motion {
        rt.morph_settle_until_sec = rt.morph_settle_until_sec.max(now_sec + MORPH_SETTLE_SEC);
    }

    let in_trans = rt.plush.as_ref().is_some_and(|r| r.is_in_transition());
    let settling = !props.reduced_motion && (now_sec < rt.morph_settle_until_sec || in_trans);
    (changed, settling)
}

/// Steps a live avatar runtime deterministically for unit tests and probes.
pub fn step_live_avatar_for_test(
    spec: &LiveAvatarSpec,
    direct_hovered: Option<bool>,
    now_sec: f64,
    now_ms: u64,
) -> LiveAvatarStepReport {
    let mut reg = registry().lock();
    let group_hovered = spec
        .hover_group_key
        .as_deref()
        .is_some_and(|k| reg.is_group_hovered(k));
    let rt = reg
        .instances
        .entry(spec.instance_key.clone())
        .or_insert_with(|| LiveAvatarRuntime::new(&spec.props.seed, now_sec));
    rt.last_seen_sec = now_sec;
    if let Some(h) = direct_hovered {
        rt.direct_hovered = h;
    }
    let interacting = rt.direct_hovered || group_hovered;
    let pointer_anim_active = pointer_gaze_anim_active(
        spec.props.follow_pointer && spec.props.document_focused,
        rt.last_pointer_move_sec,
        now_sec,
    );
    let power_active = power_anim_active(
        rt.power_start_sec,
        now_sec,
        spec.props.reduced_motion,
        spec.props.document_focused,
    );
    let mut resolve_props = spec.props.clone();
    resolve_props.follow_pointer = pointer_anim_active;
    let (resolved, interacting_changed) =
        step_runtime_controller(rt, &resolve_props, interacting, now_ms);
    let base_size = if spec.props.size_px.is_finite() {
        spec.props.size_px.clamp(8.0, 512.0)
    } else {
        32.0
    };
    let (_, settling) = sync_plush_renderer(
        rt,
        &spec.props,
        &resolved,
        spec.character,
        interacting,
        interacting_changed,
        now_sec,
        base_size,
        spec.props.document_focused,
    );
    let settling = settling && spec.props.document_focused;
    let is_animating = head_case_should_animate(
        resolved.animated,
        settling,
        interacting,
        pointer_anim_active,
        power_active,
        spec.props.reduced_motion,
        spec.props.document_focused,
    );
    rt.last_is_animating = is_animating;
    let anim_t = now_sec + resolved.initial_phase;
    let sample = rt
        .plush
        .as_mut()
        .expect("plush renderer initialized")
        .sample_plush_frame(
            if is_animating {
                anim_t
            } else {
                resolved.frozen_at.unwrap_or(0.0)
            },
            !is_animating,
        );
    LiveAvatarStepReport {
        interacting,
        resolved,
        settling,
        is_animating,
        plush_state: sample.state,
        expression: sample.expression,
        busy_dots: sample.busy_dots.len(),
        has_notif_ball: sample.notif_ball.is_some(),
        sleep_zs: sample.sleep_zs.len(),
        shake_deg: sample.shake_deg,
        gaze_yaw: sample.gaze.yaw,
        gaze_pitch: sample.gaze.pitch,
    }
}

fn paint_circular_cutout_ring(
    bounds: Bounds<Pixels>,
    ring_kind: SidebarPlushRingKind,
    dark_scheme: bool,
    window: &mut Window,
) {
    let ring = ring_kind.spec();
    let ring_rgb = if dark_scheme {
        ring.dark_fallback_rgb
    } else {
        ring.light_fallback_rgb
    };
    let pad = 2.0_f32;
    let w = f32::from(bounds.size.width) + pad * 2.0;
    let h = f32::from(bounds.size.height) + pad * 2.0;
    let ring_bounds = Bounds::new(
        point(bounds.origin.x - px(pad), bounds.origin.y - px(pad)),
        size(px(w), px(h)),
    );
    window.paint_quad(fill(ring_bounds, rgb(ring_rgb)).corner_radii(px(w.min(h) * 0.5)));
}

/// Renders an interactive, live-animated Fabushi 2.5D Head Cases avatar (or `Flat` / custom photo).
///
/// - Idle avatars render from the permanent static Head Cases cache at 0% CPU / 0 FPS.
/// - Hovering the avatar or its enclosing `hover_group_key` triggers smooth 2.5D hover reactions
///   at 24fps, then smoothly settles back to 0 FPS on leave.
/// - Clicking the avatar triggers the character's bespoke 2.8s signature power animation (without
///   stopping event propagation to parent rows/buttons).
/// - Working/Thinking/Waiting/Responded/Failed/Asleep moods animate smoothly via the bounded LRU
///   cache and 2-slot GPU image retirement ring buffer.
pub fn render_live_agent_avatar(spec: LiveAvatarSpec) -> Div {
    let base_size = if spec.props.size_px.is_finite() {
        spec.props.size_px.clamp(8.0, 512.0)
    } else {
        32.0
    };

    // Fast pre-check for remote http(s) custom image URLs that GPUI fetches asynchronously via `img(url)`.
    let default_ctrl = AgentAvatarController::new(&spec.props.seed);
    let pre_resolved = default_ctrl.resolve(&spec.props);
    if pre_resolved.uses_custom_image
        && let Some(url) = pre_resolved.active_url.as_deref()
        && (url.starts_with("http://") || url.starts_with("https://"))
    {
        let now_sec = avatar_clock_sec();
        let breathe_scale = if pre_resolved.breathe_amount > 0.0 && !spec.props.reduced_motion {
            let wave = ((std::f64::consts::TAU * now_sec) / AVATAR_BREATHE_PERIOD_SEC).cos();
            (1.0 - pre_resolved.breathe_amount * wave) as f32
        } else {
            1.0
        };
        let disp = base_size * breathe_scale;
        let inset = (base_size - disp) * 0.5;
        let url_owned = url.to_string();
        let should_tick = pre_resolved.breathe_amount > 0.0 && !spec.props.reduced_motion;
        return div()
            .relative()
            .w(px(base_size))
            .h(px(base_size))
            .flex_shrink_0()
            .opacity(pre_resolved.custom_image_opacity)
            .child(
                div()
                    .absolute()
                    .left(px(inset))
                    .top(px(inset))
                    .w(px(disp))
                    .h(px(disp))
                    .rounded_full()
                    .overflow_hidden()
                    .child(
                        img(url_owned)
                            .w_full()
                            .h_full()
                            .object_fit(ObjectFit::Cover),
                    ),
            )
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, window, cx| {
                        if should_tick {
                            schedule_throttled_window_frame(window, cx, BACKGROUND_AVATAR_FPS);
                        }
                    },
                )
                .absolute()
                .inset_0(),
            );
    }

    let spec_arc = Arc::new(spec);
    let prepaint_follow_pointer =
        spec_arc.props.follow_pointer && !spec_arc.props.reduced_motion;
    let click_instance_key = spec_arc.instance_key.clone();
    let click_reduced_motion = spec_arc.props.reduced_motion;

    div()
        .relative()
        .w(px(base_size))
        .h(px(base_size))
        .flex_shrink_0()
        .on_mouse_down(MouseButton::Left, move |_event, window, app| {
            if !click_reduced_motion && window.is_window_active() {
                if let Some(view_id) =
                    trigger_live_avatar_power_at(&click_instance_key, avatar_clock_sec())
                {
                    schedule_throttled_view_frame(window, view_id, app, HEAD_CASE_INTERACTIVE_FPS);
                }
            }
        })
        .child(
            canvas(
                move |bounds, window, _cx| {
                    prepaint_follow_pointer
                        .then(|| window.insert_hitbox(bounds, HitboxBehavior::Normal))
                },
                move |bounds, hitbox, window, cx| {
                    let now_sec = avatar_clock_sec();
                    let now_ms = avatar_clock_ms();
                    let view_id = window.current_view();
                    let window_active = window.is_window_active();
                    let window_hovered = window.is_window_hovered();
                    let window_focused = window_active;
                    let scale_factor = window.scale_factor();

                    // Only register a global pointer-move listener when `follow_pointer` is
                    // enabled on an actively visible hero/stage avatar (never O(N_bots) across
                    // sidebar rows, which already use parent `.on_hover` hover groups).
                    let move_follow_pointer =
                        spec_arc.props.follow_pointer && !spec_arc.props.reduced_motion;
                    if move_follow_pointer && window_active {
                        if let Some(move_hitbox) = hitbox.clone() {
                            let move_instance_key = spec_arc.instance_key.clone();
                            let move_bounds = bounds;
                            window.on_mouse_event(
                                move |event: &MouseMoveEvent, phase, win, app| {
                                    if phase != DispatchPhase::Bubble || !win.is_window_active() {
                                        return;
                                    }
                                    let is_over =
                                        win.is_window_hovered() && move_hitbox.is_hovered(win);
                                    let cx_px = f32::from(move_bounds.center().x);
                                    let cy_px = f32::from(move_bounds.center().y);
                                    let av_w = f32::from(move_bounds.size.width);
                                    let av_h = f32::from(move_bounds.size.height);
                                    let mx_px = f32::from(event.position.x);
                                    let my_px = f32::from(event.position.y);
                                    let move_now = avatar_clock_sec();
                                    let needs_schedule = {
                                        let mut reg = registry().lock();
                                        if let Some(rt) =
                                            reg.instances.get_mut(&move_instance_key)
                                        {
                                            evaluate_pointer_move_update(
                                                &mut rt.direct_hovered,
                                                &mut rt.pointer_gaze,
                                                &mut rt.last_pointer_move_sec,
                                                &mut rt.morph_settle_until_sec,
                                                is_over,
                                                cx_px,
                                                cy_px,
                                                av_w,
                                                av_h,
                                                mx_px,
                                                my_px,
                                                move_now,
                                            )
                                        } else {
                                            false
                                        }
                                    };
                                    if needs_schedule {
                                        schedule_throttled_view_frame(
                                            win,
                                            view_id,
                                            app,
                                            HEAD_CASE_INTERACTIVE_FPS,
                                        );
                                    }
                                },
                            );
                        }
                    }

                    // Drain any GPU sprite images from pruned instances and defer exclusively-owned
                    // drops to `on_next_frame` (never drop mid-paint or drop cache-shared images).
                    let pending_drops = {
                        let mut reg = registry().lock();
                        reg.maybe_prune(now_sec);
                        reg.drain_pending_drops()
                    };
                    if !pending_drops.is_empty() {
                        crate::ui::defer_drop_exclusive_images(window, pending_drops);
                    }

                    // Step controller and prepare frame state under lock.
                    let mut to_drop: Vec<Arc<RenderImage>> = Vec::new();
                    let mut requested_fps: Option<u32> = None;

                    // Pause live animation whenever the window is inactive
                    // so background Fabushi consumes 0% GPU/CPU.
                    let mut live_props = spec_arc.props.clone();
                    live_props.document_focused = spec_arc.props.document_focused && window_focused;

                    enum PaintPlan {
                        CustomImage {
                            image: Arc<RenderImage>,
                            disp: f32,
                            inset: f32,
                        },
                        Flat {
                            sample: super::bot_engine::BloubFrameSample,
                            ink_hex: String,
                            optical_box: f32,
                            optical_offset_y: f32,
                        },
                        Prism {
                            image: Arc<RenderImage>,
                            left_px: f32,
                            top_px: f32,
                            draw_px: f32,
                        },
                        HeadCase {
                            image: Arc<RenderImage>,
                            ring_kind: Option<SidebarPlushRingKind>,
                            dark_scheme: bool,
                            left_px: f32,
                            top_px: f32,
                            draw_px: f32,
                        },
                        Empty,
                    }

                    let plan = {
                        let mut reg = registry().lock();
                        let group_hovered = spec_arc
                            .hover_group_key
                            .as_deref()
                            .is_some_and(|k| reg.is_group_hovered(k));
                        let rt = reg
                            .instances
                            .entry(spec_arc.instance_key.clone())
                            .or_insert_with(|| LiveAvatarRuntime::new(&live_props.seed, now_sec));
                        rt.last_seen_sec = now_sec;
                        rt.last_view_id = Some(view_id);
                        if !window_active || !window_hovered {
                            rt.direct_hovered = false;
                        }
                        if !window_focused {
                            rt.pointer_gaze = None;
                        }
                        let interacting = rt.direct_hovered || group_hovered;

                        // Keep pointer-gaze reactive while the cursor is moving, then settle
                        // cleanly to 0 FPS once the pointer has been stationary for MORPH_SETTLE_SEC.
                        let pointer_anim_active = pointer_gaze_anim_active(
                            live_props.follow_pointer && window_focused,
                            rt.last_pointer_move_sec,
                            now_sec,
                        );
                        let power_active = power_anim_active(
                            rt.power_start_sec,
                            now_sec,
                            live_props.reduced_motion,
                            window_focused,
                        );
                        let mut resolve_props = live_props.clone();
                        resolve_props.follow_pointer = pointer_anim_active;

                        let (resolved, interacting_changed) =
                            step_runtime_controller(rt, &resolve_props, interacting, now_ms);

                        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
                        enum Live3dTarget {
                            Prism(PrismShapeId, PrismColorId),
                            Candy(PrismShapeId, CandyColorId),
                        }
                        let candy_target = spec_arc.candy.or(spec_arc.props.candy_override);
                        let prism_target = spec_arc.prism.or(spec_arc.props.prism_override);
                        let live_3d_target = candy_target
                            .map(|(s, c)| Live3dTarget::Candy(s, c))
                            .or_else(|| prism_target.map(|(s, c)| Live3dTarget::Prism(s, c)));

                        if resolved.uses_custom_image
                            && let Some(url) = resolved.active_url.as_deref()
                            && let Some(img_arc) = cached_custom_url_render_image(url)
                        {
                            let breathe_active = resolved.breathe_amount > 0.0
                                && !live_props.reduced_motion
                                && window_focused;
                            rt.last_is_animating = breathe_active;
                            let breathe_scale = if breathe_active {
                                let wave = ((std::f64::consts::TAU * now_sec)
                                    / AVATAR_BREATHE_PERIOD_SEC)
                                    .cos();
                                (1.0 - resolved.breathe_amount * wave) as f32
                            } else {
                                1.0
                            };
                            if breathe_active {
                                requested_fps = Some(BACKGROUND_AVATAR_FPS);
                            }
                            let disp = base_size * breathe_scale;
                            let inset = (base_size - disp) * 0.5;
                            PaintPlan::CustomImage {
                                image: img_arc,
                                disp,
                                inset,
                            }
                        } else if resolved.style == AvatarStyle::Flat
                            && spec_arc.character.is_none()
                            && spec_arc.head_case.is_none()
                            && spec_arc.props.head_case_override.is_none()
                            && live_3d_target.is_none()
                        {
                            let anim_t = now_sec + resolved.initial_phase;
                            let eng_shape = bloub_shape_to_engine(resolved.shape);
                            let eng_state = resolved.flat_state.to_parametric();
                            let mut changed = interacting_changed;
                            if rt.flat.is_none() {
                                rt.flat = Some(BloubBotEngine::new(
                                    eng_shape,
                                    resolved.expression,
                                    eng_state,
                                ));
                                rt.last_shape = Some(resolved.shape);
                                rt.last_expression = Some(resolved.expression);
                            } else if let Some(ref mut eng) = rt.flat {
                                if eng.shape() != eng_shape {
                                    eng.set_shape(eng_shape, anim_t);
                                    changed = true;
                                }
                                if eng.expression() != resolved.expression {
                                    eng.set_expression(resolved.expression, anim_t);
                                    changed = true;
                                }
                                if eng.state() != eng_state {
                                    eng.set_state(eng_state, anim_t, 0.0);
                                    changed = true;
                                }
                                if live_props.follow_pointer
                                    && !live_props.reduced_motion
                                    && window_focused
                                {
                                    if let Some((nx, ny)) = rt.pointer_gaze {
                                        eng.set_pointer(PointerKind::Mouse, nx, ny, true, anim_t);
                                    }
                                } else if eng.is_pointer_active() {
                                    eng.set_pointer(PointerKind::Mouse, 0.0, 0.0, false, anim_t);
                                    changed = true;
                                }
                            }
                            if changed && !live_props.reduced_motion && window_focused {
                                rt.morph_settle_until_sec =
                                    rt.morph_settle_until_sec.max(now_sec + MORPH_SETTLE_SEC);
                            }
                            let settling = !live_props.reduced_motion
                                && window_focused
                                && now_sec < rt.morph_settle_until_sec;
                            let is_animating = !live_props.reduced_motion
                                && window_focused
                                && (resolved.animated || settling);
                            rt.last_is_animating = is_animating;
                            if is_animating {
                                let fps = if settling || interacting || pointer_anim_active {
                                    AVATAR_FPS
                                } else {
                                    resolved.fps.max(BACKGROUND_AVATAR_FPS)
                                };
                                requested_fps = Some(fps);
                            }
                            let breathe_scale = if resolved.breathe_amount > 0.0 && is_animating {
                                let wave = ((std::f64::consts::TAU * now_sec)
                                    / AVATAR_BREATHE_PERIOD_SEC)
                                    .cos();
                                (1.0 - resolved.breathe_amount * wave) as f32
                            } else {
                                1.0
                            };
                            let sample = rt.flat.as_ref().expect("flat engine").sample(
                                if is_animating {
                                    anim_t
                                } else {
                                    resolved.frozen_at.unwrap_or(0.0)
                                },
                                !is_animating,
                            );
                            PaintPlan::Flat {
                                sample,
                                ink_hex: resolved.color,
                                optical_box: live_props.optical_box_px() * breathe_scale,
                                optical_offset_y: live_props.optical_offset_px(),
                            }
                        } else if let Some(target_3d) = live_3d_target {
                            let mut prism_changed = interacting_changed;
                            match target_3d {
                                Live3dTarget::Prism(ps, pc) => {
                                    if rt.last_prism != Some((ps, pc)) || rt.last_candy.is_some() {
                                        rt.last_prism = Some((ps, pc));
                                        rt.last_candy = None;
                                        prism_changed = true;
                                    }
                                }
                                Live3dTarget::Candy(cs, cc) => {
                                    if rt.last_candy != Some((cs, cc)) || rt.last_prism.is_some() {
                                        rt.last_candy = Some((cs, cc));
                                        rt.last_prism = None;
                                        prism_changed = true;
                                    }
                                }
                            }
                            if live_props.reduced_motion || !window_focused {
                                rt.smooth_pointer = (0.0, 0.0);
                            } else {
                                let elapsed_since_ptr = now_sec - rt.last_pointer_move_sec;
                                let gaze_returning = !interacting
                                    && rt.pointer_gaze.is_some()
                                    && elapsed_since_ptr.is_finite()
                                    && elapsed_since_ptr > MORPH_SETTLE_SEC * 0.55;
                                let (tpx, tpy) = if live_props.follow_pointer && !gaze_returning {
                                    rt.pointer_gaze.unwrap_or((0.0, 0.0))
                                } else {
                                    (0.0, 0.0)
                                };
                                rt.smooth_pointer.0 += (tpx - rt.smooth_pointer.0) * 0.22;
                                rt.smooth_pointer.1 += (tpy - rt.smooth_pointer.1) * 0.22;
                            }
                            if prism_changed && !live_props.reduced_motion && window_focused {
                                rt.morph_settle_until_sec =
                                    rt.morph_settle_until_sec.max(now_sec + MORPH_SETTLE_SEC);
                            }
                            let prism_power_active = !live_props.reduced_motion
                                && window_focused
                                && rt.power_start_sec.is_finite()
                                && (now_sec - rt.power_start_sec) >= 0.0
                                && (now_sec - rt.power_start_sec) < PRISM_POWER_DURATION_SEC;
                            let settling = !live_props.reduced_motion
                                && window_focused
                                && now_sec < rt.morph_settle_until_sec;
                            let is_animating = head_case_should_animate(
                                resolved.animated,
                                settling,
                                interacting,
                                pointer_anim_active,
                                prism_power_active,
                                live_props.reduced_motion,
                                window_focused,
                            );
                            rt.last_is_animating = is_animating;
                            if !is_animating {
                                rt.smooth_pointer = (0.0, 0.0);
                                if !pointer_anim_active {
                                    rt.pointer_gaze = None;
                                }
                            }
                            let target_pixels = plush_pixels(base_size, scale_factor);
                            if !is_animating {
                                if let Some(old) = rt.retired_image.take() {
                                    if Arc::strong_count(&old) <= 1 {
                                        to_drop.push(old);
                                    }
                                }
                                if let Some(prev) = rt.current_image.take() {
                                    rt.retired_image = Some(prev);
                                }
                                rt.current_image_pixels = 0;
                                let static_img = match target_3d {
                                    Live3dTarget::Prism(ps, pc) => cached_static_prism_render_image(
                                        ps,
                                        pc,
                                        PrismFinish::SilkyHolo,
                                        live_props.mood,
                                        target_pixels,
                                    ),
                                    Live3dTarget::Candy(cs, cc) => cached_static_candy_render_image(
                                        cs,
                                        cc,
                                        CandyFinish::Vinyl,
                                        live_props.mood,
                                        target_pixels,
                                    ),
                                };
                                PaintPlan::Prism {
                                    image: static_img,
                                    left_px: 0.0,
                                    top_px: 0.0,
                                    draw_px: base_size,
                                }
                            } else {
                                let target_fps = if settling
                                    || interacting
                                    || pointer_anim_active
                                    || prism_power_active
                                    || !live_props.motion.is_static()
                                {
                                    HEAD_CASE_INTERACTIVE_FPS
                                } else {
                                    HEAD_CASE_WORKING_FPS
                                };
                                requested_fps = Some(target_fps);
                                let min_dt = 1.0 / f64::from(target_fps.max(1));
                                let need_fresh = rt.current_image.is_none()
                                    || rt.current_image_pixels != target_pixels
                                    || prism_changed
                                    || prism_power_active
                                    || (now_sec - rt.last_frame_sec) >= min_dt * 0.85;
                                let img_to_paint = if need_fresh {
                                    let anim_t = now_sec + resolved.initial_phase;
                                    let power_t = if prism_power_active {
                                        Some(
                                            ((now_sec - rt.power_start_sec)
                                                / PRISM_POWER_DURATION_SEC)
                                                .clamp(0.001, 0.999),
                                        )
                                    } else {
                                        None
                                    };
                                    let has_gaze = rt.smooth_pointer.0.abs() > 0.015
                                        || rt.smooth_pointer.1.abs() > 0.015;
                                    let pointer_xy = if live_props.follow_pointer
                                        && window_focused
                                        && (rt.pointer_gaze.is_some() || has_gaze)
                                    {
                                        Some(rt.smooth_pointer)
                                    } else {
                                        None
                                    };
                                    let (shape_3d, prism_col_input) = match target_3d {
                                        Live3dTarget::Prism(ps, pc) => (ps, pc),
                                        Live3dTarget::Candy(cs, _) => (cs, PrismColorId::PrismRainbow),
                                    };
                                    let mut p_in = PrismMotionInput::calm(
                                        shape_3d,
                                        prism_col_input,
                                        anim_t,
                                    )
                                    .with_mood(live_props.mood)
                                    .with_activity(live_props.activity);
                                    p_in.petting = interacting
                                        && live_props.allow_hover_face.unwrap_or(true);
                                    p_in.pet_side = rt.smooth_pointer.0;
                                    p_in.pointer_xy = pointer_xy;
                                    p_in.power_t = power_t;
                                    p_in.poke_stage = rt.poke_stage;
                                    p_in.seed_hash = fnv1a_utf16_32(&live_props.seed);
                                    p_in.reduced_motion = live_props.reduced_motion;
                                    let (fresh, evicted) = match target_3d {
                                        Live3dTarget::Prism(_, _) => {
                                            cached_live_prism_render_image(&p_in, target_pixels)
                                        }
                                        Live3dTarget::Candy(_, cc) => {
                                            cached_live_candy_render_image(
                                                &p_in,
                                                cc,
                                                CandyFinish::Vinyl,
                                                target_pixels,
                                            )
                                        }
                                    };
                                    for ev in evicted {
                                        if Arc::strong_count(&ev) <= 1 {
                                            to_drop.push(ev);
                                        }
                                    }
                                    let same_frame =
                                        rt.current_image.as_ref().is_some_and(|cur| {
                                            cur.id == fresh.id || Arc::ptr_eq(cur, &fresh)
                                        });
                                    if !same_frame {
                                        if let Some(old) = rt.retired_image.take() {
                                            if Arc::strong_count(&old) <= 1 {
                                                to_drop.push(old);
                                            }
                                        }
                                        rt.retired_image =
                                            rt.current_image.replace(fresh.clone());
                                    }
                                    rt.current_image_pixels = target_pixels;
                                    rt.last_frame_sec = now_sec;
                                    fresh
                                } else {
                                    rt.current_image
                                        .clone()
                                        .expect("current_image present when !need_fresh")
                                };
                                PaintPlan::Prism {
                                    image: img_to_paint,
                                    left_px: 0.0,
                                    top_px: 0.0,
                                    draw_px: base_size,
                                }
                            }
                        } else {
                            let (changed, settling) = sync_plush_renderer(
                                rt,
                                &live_props,
                                &resolved,
                                spec_arc.character,
                                interacting,
                                interacting_changed,
                                now_sec,
                                base_size,
                                window_focused,
                            );
                            if interacting && interacting_changed {
                                rt.hover_emote_start_sec = now_sec;
                            }
                            if live_props.reduced_motion || !window_focused {
                                rt.smooth_pointer = (0.0, 0.0);
                            } else {
                                let elapsed_since_ptr = now_sec - rt.last_pointer_move_sec;
                                let gaze_returning = !interacting
                                    && rt.pointer_gaze.is_some()
                                    && elapsed_since_ptr.is_finite()
                                    && elapsed_since_ptr > MORPH_SETTLE_SEC * 0.55;
                                let (tpx, tpy) = if live_props.follow_pointer && !gaze_returning {
                                    rt.pointer_gaze.unwrap_or((0.0, 0.0))
                                } else {
                                    (0.0, 0.0)
                                };
                                rt.smooth_pointer.0 += (tpx - rt.smooth_pointer.0) * 0.18;
                                rt.smooth_pointer.1 += (tpy - rt.smooth_pointer.1) * 0.18;
                            }

                            let settling = settling && window_focused;
                            let is_animating = head_case_should_animate(
                                resolved.animated,
                                settling,
                                interacting,
                                pointer_anim_active,
                                power_active,
                                live_props.reduced_motion,
                                window_focused,
                            );
                            rt.last_is_animating = is_animating;
                            if !is_animating {
                                rt.smooth_pointer = (0.0, 0.0);
                                if !pointer_anim_active {
                                    rt.pointer_gaze = None;
                                }
                            }

                            let anim_t = now_sec + resolved.initial_phase;
                            let sample_opt = rt.plush.as_mut().map(|renderer| {
                                if is_animating {
                                    renderer.sample_plush_frame(anim_t, false)
                                } else {
                                    renderer.sample_plush_frame(
                                        resolved.frozen_at.unwrap_or(0.0),
                                        true,
                                    )
                                }
                            });

                            if let Some(sample) = sample_opt {
                                let head_case = resolve_live_head_case(&spec_arc);
                                let asleep = live_props.mood == AvatarMood::Asleep
                                    || resolved.plush_state == PlushState::Asleep;
                                let failed = live_props.mood == AvatarMood::Failed
                                    || resolved.plush_state == PlushState::Failed;
                                let waiting = live_props.mood == AvatarMood::Waiting
                                    || resolved.plush_state == PlushState::Notify
                                    || sample.notif_ball.is_some();
                                let thinking = live_props.mood == AvatarMood::Connecting
                                    || resolved.plush_state == PlushState::Thinking;
                                let working = live_props.mood == AvatarMood::Working
                                    || (resolved.busy && !thinking && !waiting && !failed && !asleep);
                                let responded = live_props.mood == AvatarMood::Responded
                                    || (resolved.plush_state == PlushState::Idle
                                        && resolved.expression == BloubExpression::Heureux);
                                let target_pixels = plush_pixels(base_size, scale_factor);

                                if !is_animating {
                                    if let Some(old) = rt.retired_image.take() {
                                        if Arc::strong_count(&old) <= 1 {
                                            to_drop.push(old);
                                        }
                                    }
                                    if let Some(prev) = rt.current_image.take() {
                                        rt.retired_image = Some(prev);
                                    }
                                    rt.current_image_pixels = 0;
                                    let static_img = cached_static_head_case_render_image(
                                        head_case,
                                        asleep,
                                        waiting,
                                        failed,
                                        responded,
                                        target_pixels,
                                    );
                                    PaintPlan::HeadCase {
                                        image: static_img,
                                        ring_kind: live_props.cutout_ring,
                                        dark_scheme: live_props.dark_scheme,
                                        left_px: 0.0,
                                        top_px: 0.0,
                                        draw_px: base_size,
                                    }
                                } else {
                                    let target_fps = if settling
                                        || interacting
                                        || pointer_anim_active
                                        || power_active
                                        || !live_props.motion.is_static()
                                    {
                                        HEAD_CASE_INTERACTIVE_FPS
                                    } else {
                                        HEAD_CASE_WORKING_FPS
                                    };
                                    requested_fps = Some(target_fps);
                                    let min_dt = 1.0 / f64::from(target_fps.max(1));
                                    let need_fresh = rt.current_image.is_none()
                                        || rt.current_image_pixels != target_pixels
                                        || changed
                                        || power_active
                                        || (now_sec - rt.last_frame_sec) >= min_dt * 0.85;

                                    let power_t = if power_active {
                                        Some(
                                            ((now_sec - rt.power_start_sec)
                                                / HEAD_CASE_POWER_DURATION_SEC)
                                                .clamp(0.001, 0.999),
                                        )
                                    } else {
                                        None
                                    };
                                    let hover_env = head_case_emote_envelope(
                                        now_sec - rt.hover_emote_start_sec,
                                        HEAD_CASE_POWER_DURATION_SEC,
                                    );
                                    let emote_k = if let Some(pt) = power_t {
                                        head_case_power_envelope(pt)
                                    } else if interacting {
                                        hover_env * 0.65
                                    } else if settling {
                                        let fade = ((rt.morph_settle_until_sec - now_sec)
                                            / MORPH_SETTLE_SEC)
                                            .clamp(0.0, 1.0);
                                        hover_env * 0.65 * fade
                                    } else if thinking || working {
                                        head_case_thinking_emote_k(anim_t)
                                    } else {
                                        0.0
                                    };
                                    let has_smooth_gaze = rt.smooth_pointer.0.abs() > 0.015
                                        || rt.smooth_pointer.1.abs() > 0.015;
                                    let pointer_xy = if live_props.follow_pointer
                                        && window_focused
                                        && (rt.pointer_gaze.is_some() || has_smooth_gaze)
                                    {
                                        Some(rt.smooth_pointer)
                                    } else {
                                        None
                                    };

                                    let img_to_paint = if need_fresh {
                                        let mut hc_in = HeadCaseMotionInput::calm(
                                            head_case,
                                            anim_t,
                                            base_size >= 64.0,
                                        );
                                        hc_in.mood = live_props.mood;
                                        hc_in.power_t = power_t;
                                        hc_in.emote_k = emote_k;
                                        hc_in.pointer_xy = pointer_xy;
                                        hc_in.asleep = asleep;
                                        hc_in.thinking = thinking;
                                        hc_in.working = working;
                                        hc_in.waiting = waiting;
                                        hc_in.responded = responded;
                                        hc_in.failed = failed;
                                        let (fresh, evicted) = cached_live_head_case_render_image(
                                            &hc_in,
                                            target_pixels,
                                        );
                                        for ev in evicted {
                                            if Arc::strong_count(&ev) <= 1 {
                                                to_drop.push(ev);
                                            }
                                        }
                                        let same_frame =
                                            rt.current_image.as_ref().is_some_and(|cur| {
                                                cur.id == fresh.id || Arc::ptr_eq(cur, &fresh)
                                            });
                                        if !same_frame {
                                            if let Some(old) = rt.retired_image.take() {
                                                if Arc::strong_count(&old) <= 1 {
                                                    to_drop.push(old);
                                                }
                                            }
                                            rt.retired_image =
                                                rt.current_image.replace(fresh.clone());
                                        }
                                        rt.current_image_pixels = target_pixels;
                                        rt.last_frame_sec = now_sec;
                                        fresh
                                    } else {
                                        rt.current_image
                                            .clone()
                                            .expect("current_image present when !need_fresh")
                                    };
                                    let shake_dx = (sample.shake_deg * 0.12) as f32;
                                    PaintPlan::HeadCase {
                                        image: img_to_paint,
                                        ring_kind: live_props.cutout_ring,
                                        dark_scheme: live_props.dark_scheme,
                                        left_px: shake_dx,
                                        top_px: 0.0,
                                        draw_px: base_size,
                                    }
                                }
                            } else {
                                rt.last_is_animating = false;
                                PaintPlan::Empty
                            }
                        }
                    };

                    if !to_drop.is_empty() {
                        crate::ui::defer_drop_exclusive_images(window, to_drop);
                    }

                    let publish_dock_mirror = spec_arc
                        .instance_key
                        .starts_with(crate::components::bots::bot_dock_overlay::FULLVIEW_DOCK_AVATAR_PREFIX);

                    match plan {
                        PaintPlan::CustomImage { image, disp, inset } => {
                            if publish_dock_mirror {
                                if let Some(old_dock_img) =
                                    crate::components::bots::bot_dock_overlay::publish_dock_avatar_frame(
                                        crate::components::bots::bot_dock_overlay::CapturedDockAvatarFrame {
                                            instance_key: spec_arc.instance_key.clone(),
                                            image_id: image.id.0 as u64,
                                            image: image.clone(),
                                            offset_x: inset,
                                            offset_y: inset,
                                            draw_size: disp,
                                            base_size,
                                            clip_circle: true,
                                        },
                                    )
                                {
                                    crate::ui::defer_drop_exclusive_images(window, [old_dock_img]);
                                }
                            }
                            let img_bounds = Bounds::new(
                                point(bounds.origin.x + px(inset), bounds.origin.y + px(inset)),
                                size(px(disp), px(disp)),
                            );
                            let _ = window.paint_image(
                                img_bounds,
                                Corners::all(px(disp * 0.5)),
                                image,
                                0,
                                false,
                            );
                        }
                        PaintPlan::Flat {
                            sample,
                            ink_hex,
                            optical_box,
                            optical_offset_y,
                        } => {
                            let box_left = (base_size - optical_box) * 0.5;
                            let box_top = (base_size - optical_box) * 0.5 + optical_offset_y;
                            if publish_dock_mirror {
                                let target_px = plush_pixels(optical_box, scale_factor);
                                let (flat_img, sig) =
                                    crate::components::bots::bot_dock_overlay::rasterize_flat_bloub_render_image(
                                        &sample,
                                        &ink_hex,
                                        target_px,
                                    );
                                if let Some(old_dock_img) =
                                    crate::components::bots::bot_dock_overlay::publish_dock_avatar_frame(
                                        crate::components::bots::bot_dock_overlay::CapturedDockAvatarFrame {
                                            instance_key: spec_arc.instance_key.clone(),
                                            image_id: sig,
                                            image: flat_img,
                                            offset_x: box_left,
                                            offset_y: box_top,
                                            draw_size: optical_box,
                                            base_size,
                                            clip_circle: false,
                                        },
                                    )
                                {
                                    crate::ui::defer_drop_exclusive_images(window, [old_dock_img]);
                                }
                            }
                            let flat_bounds = Bounds::new(
                                point(
                                    bounds.origin.x + px(box_left),
                                    bounds.origin.y + px(box_top),
                                ),
                                size(px(optical_box), px(optical_box)),
                            );
                            paint_flat_bloub(
                                flat_bounds,
                                &sample,
                                &ink_hex,
                                DEFAULT_PAPER,
                                None,
                                window,
                            );
                        }
                        PaintPlan::Prism {
                            image,
                            left_px,
                            top_px,
                            draw_px,
                        } => {
                            if publish_dock_mirror {
                                if let Some(old_dock_img) =
                                    crate::components::bots::bot_dock_overlay::publish_dock_avatar_frame(
                                        crate::components::bots::bot_dock_overlay::CapturedDockAvatarFrame {
                                            instance_key: spec_arc.instance_key.clone(),
                                            image_id: image.id.0 as u64,
                                            image: image.clone(),
                                            offset_x: left_px,
                                            offset_y: top_px,
                                            draw_size: draw_px,
                                            base_size,
                                            clip_circle: false,
                                        },
                                    )
                                {
                                    crate::ui::defer_drop_exclusive_images(window, [old_dock_img]);
                                }
                            }
                            let draw_bounds = Bounds::new(
                                point(
                                    bounds.origin.x + px(left_px),
                                    bounds.origin.y + px(top_px),
                                ),
                                size(px(draw_px), px(draw_px)),
                            );
                            let _ = window.paint_image(
                                draw_bounds,
                                Corners::default(),
                                image,
                                0,
                                false,
                            );
                        }
                        PaintPlan::HeadCase {
                            image,
                            ring_kind,
                            dark_scheme,
                            left_px,
                            top_px,
                            draw_px,
                        } => {
                            if publish_dock_mirror {
                                if let Some(old_dock_img) =
                                    crate::components::bots::bot_dock_overlay::publish_dock_avatar_frame(
                                        crate::components::bots::bot_dock_overlay::CapturedDockAvatarFrame {
                                            instance_key: spec_arc.instance_key.clone(),
                                            image_id: image.id.0 as u64,
                                            image: image.clone(),
                                            offset_x: left_px,
                                            offset_y: top_px,
                                            draw_size: draw_px,
                                            base_size,
                                            clip_circle: true,
                                        },
                                    )
                                {
                                    crate::ui::defer_drop_exclusive_images(window, [old_dock_img]);
                                }
                            }
                            let draw_bounds = Bounds::new(
                                point(
                                    bounds.origin.x + px(left_px),
                                    bounds.origin.y + px(top_px),
                                ),
                                size(px(draw_px), px(draw_px)),
                            );
                            if let Some(rk) = ring_kind {
                                paint_circular_cutout_ring(draw_bounds, rk, dark_scheme, window);
                            }
                            let _ = window.paint_image(
                                draw_bounds,
                                Corners::default(),
                                image,
                                0,
                                false,
                            );
                        }
                        PaintPlan::Empty => {}
                    }

                    if let Some(fps) = requested_fps {
                        schedule_throttled_window_frame(window, cx, fps);
                    }
                },
            )
            .w(px(base_size))
            .h(px(base_size)),
        )
}

/// Renders the live OpenBot `30×16px` 3-ball hopping plush working badge
/// (`sidebar-working-badge.css`: `960ms` cycle, `0/130/260ms` stagger, `-1.75px` hop).
pub fn render_live_working_balls_badge(
    dark_scheme: bool,
    reduced_motion: bool,
    opacity: f32,
) -> Div {
    let ball_imgs: [Option<Arc<RenderImage>>; 3] = [
        cached_ui_felt_webp_shared("openbot_plush/ui/ball-lilac.webp"),
        cached_ui_felt_webp_shared("openbot_plush/ui/ball-mint.webp"),
        cached_ui_felt_webp_shared("openbot_plush/ui/ball-pink.webp"),
    ];
    div()
        .relative()
        .w(px(WORKING_BADGE_WIDTH_PX))
        .h(px(WORKING_BADGE_HEIGHT_PX))
        .opacity(opacity)
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let window_focused = window.is_window_active();
                    let now_ms = if reduced_motion || !window_focused {
                        0
                    } else {
                        avatar_clock_ms().max(1)
                    };
                    let layout = compute_working_badge_layout(dark_scheme, reduced_motion, now_ms);
                    let pill_radius = px(layout.height_px * 0.5);
                    window.paint_quad(fill(bounds, rgb(layout.bg_rgb)).corner_radii(pill_radius));

                    // Three 7px balls separated by 1px gap inside 30px pill -> centers at 7, 15, 23px.
                    let centers_x = [7.0_f32, 15.0_f32, 23.0_f32];
                    let baseline_y = f32::from(bounds.origin.y) + layout.height_px - 3.0;
                    for idx in 0..3 {
                        let (dy, bw, bh) = layout.ball_hops[idx];
                        let bx = f32::from(bounds.origin.x) + centers_x[idx] - bw * 0.5;
                        let by = baseline_y + dy - bh;
                        let ball_bounds = Bounds::new(point(px(bx), px(by)), size(px(bw), px(bh)));
                        if let Some(ref img_arc) = ball_imgs[idx] {
                            let _ = window.paint_image(
                                ball_bounds,
                                Corners::all(px(bw.min(bh) * 0.5)),
                                img_arc.clone(),
                                0,
                                false,
                            );
                        } else {
                            window.paint_quad(
                                fill(ball_bounds, rgb(layout.ball_fallback_rgbs[idx]))
                                    .corner_radii(px(bw.min(bh) * 0.5)),
                            );
                        }
                    }

                    if !reduced_motion && window_focused {
                        schedule_throttled_window_frame(window, cx, BACKGROUND_AVATAR_FPS);
                    }
                },
            )
            .w(px(WORKING_BADGE_WIDTH_PX))
            .h(px(WORKING_BADGE_HEIGHT_PX)),
        )
}

pub const CHAT_THINKING_DOTS_WIDTH_PX: f32 = 44.0;
pub const CHAT_THINKING_DOTS_HEIGHT_PX: f32 = 26.0;
pub const CHAT_THINKING_DOTS_BALL_PX: f32 = 8.0;

/// Computes the geometry & animation snapshot for the chat-timeline 3-dot hopping pill,
/// reusing the exact 3 felt balls (`ball-lilac`, `ball-mint`, `ball-pink`) and `960ms`
/// staggered hop curve from `compute_working_badge_layout`.
pub fn compute_chat_thinking_dots_layout(
    dark_scheme: bool,
    reduced_motion: bool,
    now_ms: u64,
) -> WorkingBadgeLayoutSnapshot {
    let base = compute_working_badge_layout(dark_scheme, reduced_motion, now_ms);
    let scale = CHAT_THINKING_DOTS_BALL_PX / WORKING_BADGE_BALL_SIZE_PX;
    let scaled_hops = [
        (
            base.ball_hops[0].0 * scale,
            base.ball_hops[0].1 * scale,
            base.ball_hops[0].2 * scale,
        ),
        (
            base.ball_hops[1].0 * scale,
            base.ball_hops[1].1 * scale,
            base.ball_hops[1].2 * scale,
        ),
        (
            base.ball_hops[2].0 * scale,
            base.ball_hops[2].1 * scale,
            base.ball_hops[2].2 * scale,
        ),
    ];
    WorkingBadgeLayoutSnapshot {
        width_px: CHAT_THINKING_DOTS_WIDTH_PX,
        height_px: CHAT_THINKING_DOTS_HEIGHT_PX,
        bg_rgb: if dark_scheme { 0x262626 } else { 0xFFFFFF },
        ball_size_px: CHAT_THINKING_DOTS_BALL_PX,
        ball_hops: scaled_hops,
        ..base
    }
}

/// Renders the chat-timeline 3-dot hopping thinking pill (`44×26px`), reusing the sidebar
/// working badge's 3 hopping felt balls (`ball-lilac`, `ball-mint`, `ball-pink`) so the chat
/// stage keeps only the single top header bot avatar without duplicating animated avatars.
pub fn render_live_working_balls_pill(
    dark_scheme: bool,
    reduced_motion: bool,
    opacity: f32,
) -> Div {
    let ball_imgs: [Option<Arc<RenderImage>>; 3] = [
        cached_ui_felt_webp_shared("openbot_plush/ui/ball-lilac.webp"),
        cached_ui_felt_webp_shared("openbot_plush/ui/ball-mint.webp"),
        cached_ui_felt_webp_shared("openbot_plush/ui/ball-pink.webp"),
    ];
    let border_rgb = if dark_scheme { 0x333333 } else { 0xE2E2E6 };
    div()
        .relative()
        .flex_shrink_0()
        .w(px(CHAT_THINKING_DOTS_WIDTH_PX))
        .h(px(CHAT_THINKING_DOTS_HEIGHT_PX))
        .rounded_full()
        .border_1()
        .border_color(rgb(border_rgb))
        .bg(rgb(if dark_scheme { 0x262626 } else { 0xFFFFFF }))
        .opacity(opacity)
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let window_focused = window.is_window_active();
                    let now_ms = if reduced_motion || !window_focused {
                        0
                    } else {
                        avatar_clock_ms().max(1)
                    };
                    let layout =
                        compute_chat_thinking_dots_layout(dark_scheme, reduced_motion, now_ms);

                    // Three 8px balls separated by 2px gap inside 44px pill -> centers at 12, 22, 32px.
                    let centers_x = [12.0_f32, 22.0_f32, 32.0_f32];
                    let baseline_y = f32::from(bounds.origin.y) + layout.height_px - 8.5;
                    for idx in 0..3 {
                        let (dy, bw, bh) = layout.ball_hops[idx];
                        let bx = f32::from(bounds.origin.x) + centers_x[idx] - bw * 0.5;
                        let by = baseline_y + dy - bh;
                        let ball_bounds = Bounds::new(point(px(bx), px(by)), size(px(bw), px(bh)));
                        if let Some(ref img_arc) = ball_imgs[idx] {
                            let _ = window.paint_image(
                                ball_bounds,
                                Corners::all(px(bw.min(bh) * 0.5)),
                                img_arc.clone(),
                                0,
                                false,
                            );
                        } else {
                            window.paint_quad(
                                fill(ball_bounds, rgb(layout.ball_fallback_rgbs[idx]))
                                    .corner_radii(px(bw.min(bh) * 0.5)),
                            );
                        }
                    }

                    if !reduced_motion && window_focused {
                        schedule_throttled_window_frame(window, cx, BACKGROUND_AVATAR_FPS);
                    }
                },
            )
            .size_full(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_follow_pointer_head_case_avatar_settles_to_zero_fps_and_wakes_on_click_power() {
        // Pure guard: idle follow_pointer avatar must NOT animate when !resolved_animated,
        // !settling, !interacting, !pointer_anim_active, and !power_active.
        assert!(!head_case_should_animate(false, false, false, false, false, false, true));
        assert!(head_case_should_animate(true, false, false, false, false, false, true));
        assert!(head_case_should_animate(false, true, false, false, false, false, true));
        assert!(head_case_should_animate(false, false, true, false, false, false, true));
        assert!(head_case_should_animate(false, false, false, true, false, false, true));
        assert!(head_case_should_animate(false, false, false, false, true, false, true));
        assert!(!head_case_should_animate(true, true, true, true, true, true, true));
        assert!(!head_case_should_animate(true, true, true, true, true, false, false));

        // Stateful lifecycle: follow_pointer=true idle starts at 0 FPS, wakes on nearby pointer
        // move, settles to 0 FPS after MORPH_SETTLE_SEC, wakes on click-power, and settles to
        // 0 FPS after HEAD_CASE_POWER_DURATION_SEC.
        let key = "test-follow-pointer-idle-zero-fps";
        let mut props = AgentAvatarProps::new("hc-hero-idle-test")
            .with_size(52.0)
            .with_allow_hover_face(true)
            .with_follow_pointer(true);
        props.mood = AvatarMood::Idle;
        let spec = LiveAvatarSpec::new(key, props.clone()).with_head_case(Some(HeadCaseId::Shakya));

        let idle0 = step_live_avatar_for_test(&spec, Some(false), 50.0, 50_000);
        assert!(!idle0.is_animating, "idle follow_pointer avatar must start at 0 FPS");
        assert_eq!(idle0.resolved.fps, 0);
        assert!(!is_live_avatar_animating(key));

        // Simulate a nearby pointer move waking the avatar at t = 51.0s
        {
            let mut reg = registry().lock();
            let rt = reg.instances.get_mut(key).expect("runtime registered");
            let woke = evaluate_pointer_move_update(
                &mut rt.direct_hovered,
                &mut rt.pointer_gaze,
                &mut rt.last_pointer_move_sec,
                &mut rt.morph_settle_until_sec,
                false,
                100.0,
                100.0,
                52.0,
                52.0,
                148.0,
                112.0,
                51.0,
            );
            assert!(woke, "nearby pointer move must wake avatar");
        }
        let active = step_live_avatar_for_test(&spec, None, 51.1, 51_100);
        assert!(active.is_animating, "avatar must animate right after nearby pointer move");
        assert!(is_live_avatar_animating(key));

        // After MORPH_SETTLE_SEC + margin with stationary pointer, must return to 0 FPS.
        let settled = step_live_avatar_for_test(
            &spec,
            Some(false),
            51.0 + MORPH_SETTLE_SEC + 0.15,
            52_000,
        );
        assert!(
            !settled.is_animating,
            "stationary pointer must settle back to 0 FPS after MORPH_SETTLE_SEC"
        );
        assert_eq!(settled.resolved.fps, 0);
        assert!(!is_live_avatar_animating(key));

        // Click-to-trigger signature power wakes an idle avatar for HEAD_CASE_POWER_DURATION_SEC.
        let _ = trigger_live_avatar_power_at(key, 60.0);
        let power_mid = step_live_avatar_for_test(&spec, Some(false), 61.2, 61_200);
        assert!(power_mid.is_animating, "click-power must animate during 2.8s window");
        assert!(is_live_avatar_animating(key));

        let power_done = step_live_avatar_for_test(
            &spec,
            Some(false),
            60.0 + HEAD_CASE_POWER_DURATION_SEC + 0.35,
            63_200,
        );
        assert!(
            !power_done.is_animating,
            "click-power must settle cleanly back to 0 FPS after duration"
        );
        assert!(!is_live_avatar_animating(key));

        // Working / Thinking mood still activates animation.
        let mut working_props = props;
        working_props.mood = AvatarMood::Working;
        let working_spec = LiveAvatarSpec::new(key, working_props);
        let working = step_live_avatar_for_test(&working_spec, Some(false), 65.0, 65_000);
        assert!(working.is_animating);
        assert!(is_live_avatar_animating(key));
    }

    #[test]
    fn pointer_move_respects_proximity_deadzone_and_throttle() {
        let mut hovered = false;
        let mut gaze: Option<(f64, f64)> = None;
        let mut last_move = f64::NEG_INFINITY;
        let mut settle_until = 0.0;

        // 1. Far cursor (500px away from 44px avatar, radius=160px) is ignored with 0 redraws.
        assert!(!evaluate_pointer_move_update(
            &mut hovered,
            &mut gaze,
            &mut last_move,
            &mut settle_until,
            false,
            100.0,
            100.0,
            44.0,
            44.0,
            600.0,
            600.0,
            10.0,
        ));
        assert!(gaze.is_none());

        // 2. Cursor enters proximity radius (40px right of center) -> updates gaze & schedules.
        assert!(evaluate_pointer_move_update(
            &mut hovered,
            &mut gaze,
            &mut last_move,
            &mut settle_until,
            false,
            100.0,
            100.0,
            44.0,
            44.0,
            140.0,
            100.0,
            10.0,
        ));
        assert!(gaze.is_some());

        // 3. Sub-deadzone micro-jitter (1px => delta 0.00625 < 0.025) ignored even after 100ms.
        assert!(!evaluate_pointer_move_update(
            &mut hovered,
            &mut gaze,
            &mut last_move,
            &mut settle_until,
            false,
            100.0,
            100.0,
            44.0,
            44.0,
            141.0,
            100.0,
            10.10,
        ));

        // 4. Larger displacement arriving within 40ms throttle window (15ms) is coalesced/dropped.
        assert!(!evaluate_pointer_move_update(
            &mut hovered,
            &mut gaze,
            &mut last_move,
            &mut settle_until,
            false,
            100.0,
            100.0,
            44.0,
            44.0,
            180.0,
            120.0,
            10.015,
        ));

        // 5. Same displacement after >= 40ms throttle (50ms) updates gaze.
        assert!(evaluate_pointer_move_update(
            &mut hovered,
            &mut gaze,
            &mut last_move,
            &mut settle_until,
            false,
            100.0,
            100.0,
            44.0,
            44.0,
            180.0,
            120.0,
            10.050,
        ));

        // 6. Moving outside proximity clears active gaze ONCE (to settle to center), then ignores.
        assert!(evaluate_pointer_move_update(
            &mut hovered,
            &mut gaze,
            &mut last_move,
            &mut settle_until,
            false,
            100.0,
            100.0,
            44.0,
            44.0,
            700.0,
            700.0,
            10.20,
        ));
        assert!(gaze.is_none());
        assert!(!evaluate_pointer_move_update(
            &mut hovered,
            &mut gaze,
            &mut last_move,
            &mut settle_until,
            false,
            100.0,
            100.0,
            44.0,
            44.0,
            720.0,
            720.0,
            10.30,
        ));
    }

    #[test]
    fn head_case_live_lru_cache_hits_over_95_percent_and_evicts_lru() {
        // Pure LRU eviction order & ImageId preservation test (no disk assets required).
        let mut lru = HeadCaseLiveLruCache::new(2);
        let mk_key = |phase: u16| HeadCaseLiveFrameKey {
            head_case_id: 0,
            target_pixels: 64,
            state_bits: 0,
            quantized_phase: phase,
            quantized_power: 0,
            quantized_gaze_x: 0,
            quantized_gaze_y: 0,
        };
        let img1 = rgba_to_gpui_render_image(image::RgbaImage::new(2, 2));
        let img2 = rgba_to_gpui_render_image(image::RgbaImage::new(2, 2));
        let img3 = rgba_to_gpui_render_image(image::RgbaImage::new(2, 2));

        assert!(lru.insert(mk_key(1), img1.clone()).is_empty());
        assert!(lru.insert(mk_key(2), img2.clone()).is_empty());
        // Touch key 1 so key 2 becomes least recently used.
        let hit1 = lru.get(&mk_key(1)).expect("key 1 cached");
        assert!(Arc::ptr_eq(&hit1, &img1));
        assert_eq!(hit1.id, img1.id);

        let evicted = lru.insert(mk_key(3), img3.clone());
        assert_eq!(evicted.len(), 1);
        assert!(Arc::ptr_eq(&evicted[0], &img2), "key 2 must be evicted as LRU");
        assert!(lru.get(&mk_key(2)).is_none());
        assert!(lru.get(&mk_key(1)).is_some());
        assert!(lru.get(&mk_key(3)).is_some());

        // End-to-end quantized Head Cases live cache test: warm 1 cycle, measure steady state.
        let hc = HeadCaseId::Guanyin;
        let period = HEAD_CASE_DEFAULT_LOOP_SEC;
        let warm_steps = ((period * 24.0).ceil() as usize) + 4;
        for step in 0..warm_steps {
            let t = (step as f64) / 24.0;
            let mut input = HeadCaseMotionInput::calm(hc, t, false);
            input.thinking = true;
            input.emote_k = head_case_thinking_emote_k(t);
            let _ = cached_live_head_case_render_image_with_status(&input, 64);
        }

        let mut hits = 0usize;
        let total = 200usize;
        let mut prev: Option<(HeadCaseLiveFrameKey, Arc<RenderImage>)> = None;
        for step in warm_steps..(warm_steps + total) {
            let t = (step as f64) / 24.0;
            let mut input = HeadCaseMotionInput::calm(hc, t, false);
            input.thinking = true;
            input.emote_k = head_case_thinking_emote_k(t);
            let (key, _) = quantize_head_case_motion_input(&input, 64);
            let (img, evicted, hit) = cached_live_head_case_render_image_with_status(&input, 64);
            if hit {
                hits += 1;
            }
            assert!(
                evicted.is_empty(),
                "single active head case must not evict from 256-entry LRU"
            );
            if let Some((prev_key, ref prev_img)) = prev {
                if prev_key == key {
                    assert_eq!(prev_img.id, img.id, "cache hit must preserve exact ImageId");
                    assert!(Arc::ptr_eq(prev_img, &img));
                }
            }
            prev = Some((key, img));
        }
        let hit_rate = (hits as f64) / (total as f64);
        assert!(
            hit_rate >= 0.95,
            "steady-state Head Cases live LRU hit rate must be >= 95%, got {:.1}% ({hits}/{total})",
            hit_rate * 100.0
        );
    }
}
