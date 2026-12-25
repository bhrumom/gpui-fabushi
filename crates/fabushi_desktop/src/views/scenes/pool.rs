//! 4-Slot Directional Lookahead Live View Recycler Pool (`[N - dir, N, N + dir, N + 2*dir]`),
//! macOS Trackpad Inertia Physics, Adaptive Performance Tiering, and Keycap Hint Parsing for
//! Fabushi Swipe Feed ("刷一刷").

use std::time::Instant;

/// Maximum simultaneously warm live WebView / CEF tab slots:
/// `1` backward neighbor (`N - dir`), `1` active (`N`), and `2` forward directional lookahead
/// neighbors (`N + dir` and `N + 2*dir`).
pub const MAX_LIVE_POOL_SLOTS: usize = 4;

/// Base stabilization window (ms) after active slide `N` reaches True Visual Ready before
/// starting 1-deep directional neighbor (`N + dir`) single-frame GPU prewarm (`1200 ms` keeps
/// active slide `N` completely contention-free during rapid browsing and shader warmups).
pub const PREWARM_STABILIZE_DELAY_MS: u64 = 1200;

/// Stabilization window (ms) when active slide `N` entered via **warm promotion** (`1200 ms`,
/// strictly after the hardware spring settles so rapid TikTok-style browsing never starts
/// wasteful background WebGL shader compilations).
pub const PREWARM_WARM_PROMOTION_DELAY_MS: u64 = 1200;

/// Minimum active slide FPS required before launching background neighbor WebGL prewarming
/// (`>= 35 FPS` ensures background shader compilation never starves an already-heavy scene).
pub const PREWARM_FPS_HEALTH_THRESHOLD: u32 = 35;

/// Maximum deferral window (ms) matching [`PREWARM_STABILIZE_DELAY_MS`].
pub const PREWARM_MAX_DEFER_FALLBACK_MS: u64 = PREWARM_STABILIZE_DELAY_MS;

/// Maximum live WebGL background prewarm lookahead depth (`1` = strictly `N + dir` only).
pub const MAX_BACKGROUND_PREWARM_DEPTH: usize = 1;

/// Watchdog timeout (ms) for a stalled background prewarm slot (`6_000 ms`) so a broken neighbor
/// never deadlocks `has_background_slot_prewarming` for subsequent slides.
pub const PREWARM_TIMEOUT_MS: u64 = 6_000;

/// Rapid-swipe cold-navigation debounce window (ms) so fast swiping across cold slides glides
/// posters immediately and skips booting intermediate WebViews until the user pauses.
pub const RAPID_SWIPE_COLD_NAV_DEBOUNCE_MS: u64 = 140;

/// Re-check interval (ms) retained for API compatibility.
pub const PREWARM_RETRY_POLL_MS: u64 = 120;

/// Duration (ms) of the TikTok-grade damped-spring vertical swipe transition before settling
/// strictly to 0-FPS idle (driven via display-vsync `window.request_animation_frame()` on
/// Linux/Windows CEF; macOS runs hardware `CASpringAnimation` in `MacSceneDeck` at 120Hz ProMotion).
pub const SWIPE_TRANSITION_DURATION_MS: u64 = 180;

/// Tuned macOS 120Hz ProMotion hardware `CASpringAnimation` minimum swipe duration (`195 ms`,
/// seeded by gesture velocity and allowed to settle at true `CASpringAnimation.settlingDuration`).
pub const MACOS_SWIPE_SPRING_DURATION_MS: u32 = 195;

/// Legacy frame interval constant (retained for public API compatibility; non-macOS transitions
/// now pace directly on display vsync via `window.request_animation_frame()`).
pub const SWIPE_TRANSITION_FRAME_MS: u64 = 8;

/// Cumulative vertical scroll threshold (in logical pixels) required to trigger one slide switch.
pub const SWIPE_WHEEL_THRESHOLD_PX: f32 = 40.0;

/// Minimum quiet gap (ms) after which a trackpad momentum gesture is considered finished.
pub const SWIPE_INERTIA_GAP_RESET_MS: u128 = 150;

/// Honest pre-warm lifecycle state of the upcoming (`N + dir`) slide for top-bar UI telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NextSlotPrewarmStatus {
    /// Stagger delay has not elapsed yet or `N + dir` is not eligible for live prewarming.
    #[default]
    Idle,
    /// `N + dir` is actively rendering invisibly in `Prewarming` presentation toward Frame 1.
    Prewarming,
    /// `N + dir` reached True Visual Ready (`FirstFrameReady`) and is parked at 0% GPU/audio.
    Ready,
}

/// Returns the stabilization delay (ms) before starting directional neighbor (`N + dir`) prewarm:
/// - [`PREWARM_WARM_PROMOTION_DELAY_MS`] (`220 ms`) when `N` entered via warm promotion (post-spring).
/// - [`PREWARM_STABILIZE_DELAY_MS`] (`550 ms`) when `N` cold-booted.
#[inline]
pub const fn effective_prewarm_delay_ms(was_warm_promoted: bool) -> u64 {
    if was_warm_promoted {
        PREWARM_WARM_PROMOTION_DELAY_MS
    } else {
        PREWARM_STABILIZE_DELAY_MS
    }
}

/// Evaluates whether directional neighbor (`N + dir` -> `N + 2*dir`) prewarming is permitted,
/// using the `220 ms` post-spring window when `N` was warm-promoted vs `550 ms` on cold boot.
#[inline]
pub const fn is_fast_prewarm_eligible(
    active_warm_ready: bool,
    stage_occluded: bool,
    was_warm_promoted: bool,
    elapsed_since_ready_ms: u64,
) -> bool {
    active_warm_ready
        && !stage_occluded
        && elapsed_since_ready_ms >= effective_prewarm_delay_ms(was_warm_promoted)
}

/// Evaluates whether 1-deep directional neighbor (`N + dir`) prewarming is permitted:
/// - Never prewarms while `N` is cold or occluded.
/// - Holds off for [`PREWARM_STABILIZE_DELAY_MS`] (`1200 ms`) so active slide `N` stabilizes.
/// - Enforces healthy active framerate (`live_fps >= PREWARM_FPS_HEALTH_THRESHOLD`, `35 FPS`) when
///   telemetry is reported so background WebGL compilation never starves a heavy scene.
#[inline]
pub const fn is_fps_gated_prewarm_eligible(
    active_warm_ready: bool,
    stage_occluded: bool,
    elapsed_since_ready_ms: u64,
    live_fps: Option<u32>,
) -> bool {
    if !is_fast_prewarm_eligible(
        active_warm_ready,
        stage_occluded,
        false,
        elapsed_since_ready_ms,
    ) {
        return false;
    }
    match live_fps {
        Some(fps) => fps >= PREWARM_FPS_HEALTH_THRESHOLD,
        None => true,
    }
}

/// Returns `true` ONLY when `WkWebViewEvent::LoadingChanged { is_loading: false }` may mark a
/// slot `warm_ready`. Third-party `HostedUrl` websites have no injected `tour_bridge_js` and rely
/// on navigation finish; all loopback `.fapp`/scene slides MUST wait for True Visual Ready
/// (`SceneBridgeEventKind::FirstFrameReady`) so `"下屏已预热"` never fires on loading bars.
#[inline]
pub const fn should_loading_finished_mark_warm_ready(is_hosted: bool) -> bool {
    is_hosted
}

/// Returns `true` when `on_plugin_installed` should trigger a fresh stage sync/load. If the
/// active pool slot is already warm or actively loading a valid URL (e.g., already streamed from
/// RAM), returning `false` avoids a disruptive mid-playback reload storm.
#[inline]
pub fn should_reload_slot_on_plugin_installed(slot_warm_ready: bool, slot_url: &str) -> bool {
    !slot_warm_ready && slot_url.trim().is_empty()
}

/// Performance / Static-at-Boot AOT WebGL2 Turbo Governor tier passed to the loopback runtime
/// (`?dpr=auto|turbo|extreme|crisp`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScenePerfTier {
    /// Default smart static-at-boot AOT profile (`1.0x` heavy / `1.25x` medium / `1.5x` light).
    #[default]
    Auto,
    /// High FPS static-at-boot profile (`0.85x–1.0x` DPR cap, 1024 shadow cap, 0x MSAA).
    Turbo,
    /// Extreme FPS lock static-at-boot profile (`0.75x–0.9x` DPR cap, 512 shadow cap, 0x MSAA).
    Extreme,
    /// Native Retina clarity (`devicePixelRatio` uncapped, creation-time downgrades bypassed).
    Crisp,
}

impl ScenePerfTier {
    pub const fn as_dpr_param(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Turbo => "turbo",
            Self::Extreme => "extreme",
            Self::Crisp => "crisp",
        }
    }

    pub const fn next_cycle(self) -> Self {
        match self {
            Self::Auto => Self::Turbo,
            Self::Turbo => Self::Extreme,
            Self::Extreme => Self::Crisp,
            Self::Crisp => Self::Auto,
        }
    }

    pub fn localized_label(self, lang: &str) -> &'static str {
        let is_zh = lang.starts_with("zh");
        match (self, is_zh) {
            (Self::Auto, true) => "⚡ 流畅",
            (Self::Auto, false) => "⚡ Smooth",
            (Self::Turbo, true) => "🚀 极速",
            (Self::Turbo, false) => "🚀 Turbo",
            (Self::Extreme, true) => "🔥 极限锁帧",
            (Self::Extreme, false) => "🔥 Extreme",
            (Self::Crisp, true) => "✨ 原画",
            (Self::Crisp, false) => "✨ Native",
        }
    }
}

/// 120Hz critically-damped spring vertical swipe transition controller.
///
/// Animates outgoing/incoming slide vertical offsets over [`SWIPE_TRANSITION_DURATION_MS`] (180ms)
/// and settles strictly to `is_active() == false` (`0.0px` offset, **0-FPS idle**) once finished.
#[derive(Debug, Clone)]
pub struct SwipeSpringTransition {
    active: bool,
    dir: i8,
    generation: u64,
    started_at: Option<Instant>,
    initial_distance_px: f32,
    progress: f32,
    incoming_offset_y_px: f32,
    outgoing_offset_y_px: f32,
}

impl Default for SwipeSpringTransition {
    fn default() -> Self {
        Self {
            active: false,
            dir: 0,
            generation: 0,
            started_at: None,
            initial_distance_px: 0.0,
            progress: 1.0,
            incoming_offset_y_px: 0.0,
            outgoing_offset_y_px: 0.0,
        }
    }
}

impl SwipeSpringTransition {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a new 180ms damped-spring vertical transition in direction `dir` (`+1` next, `-1` prev)
    /// across `stage_height_px`, returning its monotonic generation ID.
    pub fn start(&mut self, dir: i8, stage_height_px: f32) -> u64 {
        self.start_at(dir, stage_height_px, Instant::now())
    }

    /// Deterministic timestamped variant of [`Self::start`] for physics & 0-FPS idle tests.
    pub fn start_at(&mut self, dir: i8, stage_height_px: f32, now: Instant) -> u64 {
        let step = if dir >= 0 { 1 } else { -1 };
        let dist = if stage_height_px.is_finite() && stage_height_px > 40.0 {
            (stage_height_px * 0.42).clamp(120.0, 380.0)
        } else {
            240.0
        };
        self.generation = self.generation.wrapping_add(1).max(1);
        self.active = true;
        self.dir = step;
        self.started_at = Some(now);
        self.initial_distance_px = dist;
        self.progress = 0.0;
        self.incoming_offset_y_px = (step as f32) * dist;
        self.outgoing_offset_y_px = 0.0;
        self.generation
    }

    /// Immediately settles the transition to 0-FPS idle and bumps generation so any pending timer exits.
    pub fn cancel(&mut self) {
        if self.active || self.incoming_offset_y_px != 0.0 || self.outgoing_offset_y_px != 0.0 {
            self.generation = self.generation.wrapping_add(1).max(1);
        }
        self.active = false;
        self.started_at = None;
        self.progress = 1.0;
        self.incoming_offset_y_px = 0.0;
        self.outgoing_offset_y_px = 0.0;
    }

    /// Advances the spring curve to `now`. Returns `true` while still animating, or `false` once
    /// settled strictly at `0.0px` (0-FPS idle).
    pub fn sample_at(&mut self, now: Instant) -> bool {
        if !self.active {
            return false;
        }
        let Some(start) = self.started_at else {
            self.cancel();
            return false;
        };
        let elapsed_ms = now.saturating_duration_since(start).as_secs_f32() * 1000.0;
        let duration_ms = SWIPE_TRANSITION_DURATION_MS as f32;
        if elapsed_ms >= duration_ms {
            self.active = false;
            self.started_at = None;
            self.progress = 1.0;
            self.incoming_offset_y_px = 0.0;
            self.outgoing_offset_y_px = -(self.dir as f32) * self.initial_distance_px;
            return false;
        }
        let u = (elapsed_ms / duration_ms).clamp(0.0, 1.0);
        // Normalized critically-damped spring: s(u) = (1 - (1 + w*u) * exp(-w*u)) / norm
        const OMEGA: f32 = 7.5;
        let end_decay = (1.0 + OMEGA) * (-OMEGA).exp();
        let norm = (1.0 - end_decay).max(0.0001);
        let eased = ((1.0 - (1.0 + OMEGA * u) * (-OMEGA * u).exp()) / norm).clamp(0.0, 1.0);
        self.progress = eased;
        let sign = self.dir as f32;
        self.incoming_offset_y_px = sign * self.initial_distance_px * (1.0 - eased);
        self.outgoing_offset_y_px = -sign * self.initial_distance_px * eased;
        true
    }

    #[inline]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    #[inline]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[inline]
    pub const fn dir(&self) -> i8 {
        self.dir
    }

    #[inline]
    pub const fn progress(&self) -> f32 {
        self.progress
    }

    #[inline]
    pub const fn incoming_offset_y_px(&self) -> f32 {
        self.incoming_offset_y_px
    }

    #[inline]
    pub const fn outgoing_offset_y_px(&self) -> f32 {
        self.outgoing_offset_y_px
    }

    #[inline]
    pub fn outgoing_opacity(&self) -> f32 {
        if !self.active {
            return 0.0;
        }
        (1.0 - self.progress).clamp(0.0, 1.0).powf(1.25)
    }
}

/// Metadata tracked per warm slide in the 4-slot live stage pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PooledSlotMeta {
    pub item_id: String,
    pub slug: String,
    pub url: String,
    pub is_hosted: bool,
    pub warm_ready: bool,
    pub preloaded_paused: bool,
    pub last_used_seq: u64,
}

/// One warm pooled live WebView / CEF tab slot.
#[derive(Debug)]
pub struct StageSlot<H> {
    pub slot_idx: usize,
    pub is_prewarming: bool,
    pub meta: PooledSlotMeta,
    pub handle: H,
}

/// Generic 4-slot (`[N - dir, N, N + dir, N + 2*dir]`) fixed-handle recycler pool for macOS
/// `EmbeddedWkWebView` instances and Linux/Windows `CefEngineHost` tab IDs (`u64`).
///
/// Loopback handles evicted outside `[N - dir, N, N + dir, N + 2*dir]` are parked & recycled into
/// `recycled` rather than destroyed/recreated on swipe, eliminating macOS `WKWebView` allocation
/// stalls while keeping at most 4 OS views alive across 100+ swipes.
#[derive(Debug)]
pub struct LiveStagePool<H> {
    slots: Vec<StageSlot<H>>,
    recycled: Vec<(usize, H)>,
    next_slot_idx: usize,
    seq: u64,
    max_slots: usize,
}

impl<H> Default for LiveStagePool<H> {
    fn default() -> Self {
        Self::new(MAX_LIVE_POOL_SLOTS)
    }
}

impl<H> LiveStagePool<H> {
    pub fn new(max_slots: usize) -> Self {
        let cap = max_slots.max(1);
        Self {
            slots: Vec::with_capacity(cap),
            recycled: Vec::with_capacity(cap),
            next_slot_idx: 0,
            seq: 0,
            max_slots: cap,
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn recycled_count(&self) -> usize {
        self.recycled.len()
    }

    pub fn total_allocated_handles(&self) -> usize {
        self.slots.len() + self.recycled.len()
    }

    pub fn allocate_slot_idx(&mut self) -> usize {
        let idx = self.next_slot_idx;
        self.next_slot_idx = self.next_slot_idx.wrapping_add(1);
        idx
    }

    pub fn take_recycled_handle(&mut self) -> Option<(usize, H)> {
        self.recycled.pop()
    }

    pub fn push_recycled_handle(&mut self, slot_idx: usize, handle: H) {
        self.recycled.push((slot_idx, handle));
    }

    pub fn contains_item(&self, item_id: &str) -> bool {
        self.slots.iter().any(|s| s.meta.item_id == item_id)
    }

    pub fn get(&self, item_id: &str) -> Option<&StageSlot<H>> {
        self.slots.iter().find(|s| s.meta.item_id == item_id)
    }

    pub fn get_mut(&mut self, item_id: &str) -> Option<&mut StageSlot<H>> {
        self.slots.iter_mut().find(|s| s.meta.item_id == item_id)
    }

    pub fn get_by_slot_idx(&self, slot_idx: usize) -> Option<&StageSlot<H>> {
        self.slots.iter().find(|s| s.slot_idx == slot_idx)
    }

    pub fn get_mut_by_slot_idx(&mut self, slot_idx: usize) -> Option<&mut StageSlot<H>> {
        self.slots.iter_mut().find(|s| s.slot_idx == slot_idx)
    }

    pub fn get_recycled_mut_by_slot_idx(&mut self, slot_idx: usize) -> Option<&mut H> {
        self.recycled
            .iter_mut()
            .find_map(|(idx, handle)| (*idx == slot_idx).then_some(handle))
    }

    pub fn is_slot_idx_alive(&self, slot_idx: usize) -> bool {
        self.slots.iter().any(|s| s.slot_idx == slot_idx)
            || self.recycled.iter().any(|(idx, _)| *idx == slot_idx)
    }

    pub fn is_warm_ready(&self, item_id: &str) -> bool {
        self.get(item_id).is_some_and(|s| s.meta.warm_ready)
    }

    pub fn is_slot_prewarming(&self, item_id: &str) -> bool {
        self.get(item_id)
            .is_some_and(|s| s.is_prewarming && !s.meta.warm_ready)
    }

    /// Returns `true` if ANY non-active background slot is currently prewarming toward Frame 1
    /// (`is_prewarming && !warm_ready`), enforcing strict 1-at-a-time staggered background shader
    /// compilation (NEVER two background slots compiling shaders concurrently!).
    pub fn has_background_slot_prewarming(&self, active_item_id: Option<&str>) -> bool {
        self.slots.iter().any(|s| {
            active_item_id != Some(s.meta.item_id.as_str())
                && s.is_prewarming
                && !s.meta.warm_ready
        })
    }

    /// Selects the single next directional lookahead target (`N + dir` first, cascading to
    /// `N + 2*dir` ONLY after `N + dir` reaches `warm_ready` and self-pauses at 0% GPU).
    /// Returns `None` while active `N` is cold or any background slot is actively prewarming.
    pub fn select_next_cascade_prewarm_target<'a>(
        &self,
        active_item_id: &str,
        directional_lookahead_ids: &[&'a str],
    ) -> Option<&'a str> {
        if !self.is_warm_ready(active_item_id)
            || self.has_background_slot_prewarming(Some(active_item_id))
        {
            return None;
        }
        for &candidate_id in directional_lookahead_ids {
            if candidate_id == active_item_id {
                continue;
            }
            if self.is_warm_ready(candidate_id) {
                continue;
            }
            return Some(candidate_id);
        }
        None
    }

    /// Immediately marks an outgoing active slot (`item_id`) suspended (`preloaded_paused = true`,
    /// `is_prewarming = false`) at millisecond 0 of a swipe transition, invoking `on_suspend`
    /// (to send `SCENE_SUSPEND_JS`) strictly once when transitioning from live -> paused so
    /// 100% of GPU bandwidth goes to the incoming slide during the spring glide.
    pub fn suspend_outgoing_immediately<F>(&mut self, item_id: &str, on_suspend: F) -> bool
    where
        F: FnOnce(&mut StageSlot<H>),
    {
        let Some(slot) = self.get_mut(item_id) else {
            return false;
        };
        slot.is_prewarming = false;
        if !slot.meta.preloaded_paused {
            slot.meta.preloaded_paused = true;
            on_suspend(slot);
            true
        } else {
            false
        }
    }

    /// Marks the pooled slot matching `key` (`item_id`, `app_id`, or `slug`, case-insensitive)
    /// as `warm_ready = true` and `is_prewarming = false`, returning its `item_id` when found.
    pub fn mark_warm_ready_by_key(&mut self, key: &str) -> Option<String> {
        let needle = key.trim();
        if needle.is_empty() {
            return None;
        }
        for slot in &mut self.slots {
            if slot.meta.item_id.eq_ignore_ascii_case(needle)
                || slot.meta.slug.eq_ignore_ascii_case(needle)
            {
                slot.meta.warm_ready = true;
                slot.is_prewarming = false;
                return Some(slot.meta.item_id.clone());
            }
        }
        None
    }

    /// Marks the pooled slot matching `slug` (or `item_id`/`app_id`, case-insensitive) as
    /// `warm_ready = true` and returns its `item_id` when found.
    pub fn mark_warm_ready_by_slug(&mut self, slug: &str) -> Option<String> {
        self.mark_warm_ready_by_key(slug)
    }

    /// Atomically clears `is_prewarming` & `warm_ready` on a background slot that errored or hit
    /// [`PREWARM_TIMEOUT_MS`] (`6_000 ms`) so a stalled/broken neighbor never deadlocks future
    /// background prewarms.
    pub fn mark_prewarm_failed_by_key(&mut self, key: &str) -> Option<String> {
        let needle = key.trim();
        if needle.is_empty() {
            return None;
        }
        for slot in &mut self.slots {
            if slot.meta.item_id.eq_ignore_ascii_case(needle)
                || slot.meta.slug.eq_ignore_ascii_case(needle)
            {
                slot.is_prewarming = false;
                slot.meta.warm_ready = false;
                slot.meta.preloaded_paused = true;
                return Some(slot.meta.item_id.clone());
            }
        }
        None
    }

    /// Updates `last_used_seq` for `item_id` so LRU eviction keeps recently visited slides.
    pub fn touch(&mut self, item_id: &str) -> bool {
        let seq = self.next_seq();
        if let Some(slot) = self.slots.iter_mut().find(|s| s.meta.item_id == item_id) {
            slot.meta.last_used_seq = seq;
            true
        } else {
            false
        }
    }

    /// Removes and returns the slot for `item_id`, if present.
    pub fn remove_by_item_id(&mut self, item_id: &str) -> Option<StageSlot<H>> {
        let pos = self.slots.iter().position(|s| s.meta.item_id == item_id)?;
        Some(self.slots.remove(pos))
    }

    /// Inserts or replaces a slot for `meta.item_id`, then evicts any slot whose `item_id` is
    /// outside `keep_ids` (and enforces `max_slots` via oldest `last_used_seq`).
    /// Returns all evicted slots so the caller can release WebGL contexts & OS handles cleanly.
    pub fn upsert_and_evict_outside(
        &mut self,
        mut meta: PooledSlotMeta,
        handle: H,
        keep_ids: &[&str],
    ) -> Vec<StageSlot<H>> {
        let mut evicted = Vec::new();
        meta.last_used_seq = self.next_seq();
        if let Some(pos) = self.slots.iter().position(|s| s.meta.item_id == meta.item_id) {
            evicted.push(self.slots.remove(pos));
        }
        let slot_idx = self.allocate_slot_idx();
        let is_prewarming = meta.preloaded_paused && !meta.warm_ready;
        self.slots.push(StageSlot {
            slot_idx,
            is_prewarming,
            meta,
            handle,
        });
        evicted.extend(self.evict_outside(keep_ids));
        evicted
    }

    /// Recycles loopback slots outside `keep_ids` (and LRU overflow beyond `max_slots`) into
    /// `self.recycled` by invoking `on_recycle` instead of destroying their OS handles.
    /// Isolated third-party `is_hosted` slots are never recycled and are returned for teardown.
    pub fn recycle_outside<F>(&mut self, keep_ids: &[&str], mut on_recycle: F) -> Vec<StageSlot<H>>
    where
        F: FnMut(&mut StageSlot<H>),
    {
        let evicted = self.evict_outside(keep_ids);
        let mut to_destroy = Vec::new();
        for mut slot in evicted {
            if !slot.meta.is_hosted {
                slot.is_prewarming = false;
                on_recycle(&mut slot);
                self.recycled.push((slot.slot_idx, slot.handle));
            } else {
                to_destroy.push(slot);
            }
        }
        to_destroy
    }

    /// Inserts a bound slot carrying a fixed `slot_idx` (either newly allocated or popped via
    /// [`Self::take_recycled_handle`]), recycling any non-hosted displaced slots outside `keep_ids`.
    /// Returns any isolated `is_hosted` slots that must be destroyed.
    pub fn insert_bound_and_recycle_outside<F>(
        &mut self,
        slot_idx: usize,
        is_prewarming: bool,
        mut meta: PooledSlotMeta,
        handle: H,
        keep_ids: &[&str],
        mut on_recycle: F,
    ) -> Vec<StageSlot<H>>
    where
        F: FnMut(&mut StageSlot<H>),
    {
        let mut to_destroy = Vec::new();
        meta.last_used_seq = self.next_seq();
        if let Some(pos) = self.slots.iter().position(|s| s.meta.item_id == meta.item_id) {
            let mut old = self.slots.remove(pos);
            if !old.meta.is_hosted {
                old.is_prewarming = false;
                on_recycle(&mut old);
                self.recycled.push((old.slot_idx, old.handle));
            } else {
                to_destroy.push(old);
            }
        }
        self.slots.push(StageSlot {
            slot_idx,
            is_prewarming,
            meta,
            handle,
        });
        to_destroy.extend(self.recycle_outside(keep_ids, on_recycle));
        to_destroy
    }

    /// Evicts any slot whose `item_id` is not listed in `keep_ids`, then trims to `max_slots`
    /// by dropping the least recently used entries.
    pub fn evict_outside(&mut self, keep_ids: &[&str]) -> Vec<StageSlot<H>> {
        let mut evicted = Vec::new();
        let mut idx = 0;
        while idx < self.slots.len() {
            let keep = keep_ids.iter().any(|id| *id == self.slots[idx].meta.item_id);
            if !keep {
                evicted.push(self.slots.remove(idx));
            } else {
                idx += 1;
            }
        }
        while self.slots.len() > self.max_slots {
            if let Some((oldest_idx, _)) = self
                .slots
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.meta.last_used_seq)
            {
                evicted.push(self.slots.remove(oldest_idx));
            } else {
                break;
            }
        }
        evicted
    }

    /// Drains and returns all active bound slots.
    pub fn evict_all(&mut self) -> Vec<StageSlot<H>> {
        std::mem::take(&mut self.slots)
    }

    /// Drains and returns EVERY handle owned by the pool (both bound slots and recycled spares)
    /// for final teardown when the workspace is dropped.
    pub fn drain_all_handles(&mut self) -> Vec<H> {
        let mut out: Vec<H> = self.slots.drain(..).map(|s| s.handle).collect();
        out.extend(self.recycled.drain(..).map(|(_, h)| h));
        out
    }

    pub fn for_each_recycled_mut(&mut self, mut f: impl FnMut(usize, &mut H)) {
        for (idx, handle) in &mut self.recycled {
            f(*idx, handle);
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &StageSlot<H>> {
        self.slots.iter()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut StageSlot<H>> {
        self.slots.iter_mut()
    }
}

/// Momentum-aware vertical swipe physics controller for macOS trackpad inertia and discrete
/// mouse wheel clicks.
///
/// Prevents a single macOS inertial trackpad flick (which streams decaying wheel events for
/// 600–1200ms) from jumping 2–4 slides, while allowing immediate direction reversals, crisp
/// discrete mouse-wheel notches, and intentional rapid second flicks (velocity re-acceleration).
#[derive(Debug, Clone, Default)]
pub struct SwipeWheelController {
    accum_dy: f32,
    last_event_at: Option<Instant>,
    last_switch_at: Option<Instant>,
    last_switch_dir: i8,
    awaiting_inertia_end: bool,
    min_abs_since_switch: f32,
}

impl SwipeWheelController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.accum_dy = 0.0;
        self.last_event_at = None;
        self.awaiting_inertia_end = false;
        self.min_abs_since_switch = f32::MAX;
    }

    /// Arms the momentum-tail filter when an external surface (e.g. `WKWebView` JS bridge
    /// `SwipeNext`/`SwipePrev`) switches slides mid-flick, preventing decaying macOS trackpad
    /// inertia events falling onto GPUI chrome/loading overlays from triggering a second switch.
    pub fn arm_external_swipe_cooldown(&mut self, dir: i8) {
        self.arm_external_swipe_cooldown_at(dir, Instant::now());
    }

    /// Deterministic timestamped variant of [`Self::arm_external_swipe_cooldown`] for tests.
    pub fn arm_external_swipe_cooldown_at(&mut self, dir: i8, now: Instant) {
        let step = if dir >= 0 { 1 } else { -1 };
        self.accum_dy = 0.0;
        self.last_event_at = Some(now);
        self.last_switch_at = Some(now);
        self.last_switch_dir = step;
        self.awaiting_inertia_end = true;
        self.min_abs_since_switch = 48.0;
    }

    /// Feeds a vertical wheel delta (`dy > 0` = scroll down -> next item, `dy < 0` = prev item)
    /// and returns `+1` (next), `-1` (prev), or `0` (absorbed / accumulating / inertia tail).
    pub fn push_delta(&mut self, dy: f32) -> i8 {
        self.push_delta_at(dy, Instant::now())
    }

    /// Deterministic timestamped variant for unit tests and physics verification.
    pub fn push_delta_at(&mut self, dy: f32, now: Instant) -> i8 {
        if !dy.is_finite() || dy.abs() < 1.5 {
            return 0;
        }
        let abs_dy = dy.abs();
        let dir: i8 = if dy > 0.0 { 1 } else { -1 };

        // Quiet gap between wheel events means previous macOS momentum gesture finished.
        if let Some(prev_ev) = self.last_event_at {
            if now.duration_since(prev_ev).as_millis() >= SWIPE_INERTIA_GAP_RESET_MS {
                self.accum_dy = 0.0;
                self.awaiting_inertia_end = false;
                self.min_abs_since_switch = f32::MAX;
            }
        }
        self.last_event_at = Some(now);

        let since_switch_ms = self
            .last_switch_at
            .map_or(u128::MAX, |t| now.duration_since(t).as_millis());

        if self.awaiting_inertia_end {
            let reversed = dir != self.last_switch_dir && since_switch_ms >= 140;
            let deliberate_new_flick = dir == self.last_switch_dir
                && since_switch_ms >= 260
                && abs_dy > self.min_abs_since_switch * 1.55 + 14.0;
            let long_sustained_notch =
                dir == self.last_switch_dir && since_switch_ms >= 850 && abs_dy >= 36.0;
            if reversed || deliberate_new_flick || long_sustained_notch {
                self.awaiting_inertia_end = false;
                self.accum_dy = 0.0;
                self.min_abs_since_switch = f32::MAX;
            } else {
                self.min_abs_since_switch = self.min_abs_since_switch.min(abs_dy);
                return 0;
            }
        }

        if dir == self.last_switch_dir && since_switch_ms < 220 {
            return 0;
        }

        if self.accum_dy != 0.0 && self.accum_dy.signum() != dy.signum() {
            self.accum_dy = 0.0;
        }
        self.accum_dy += dy;

        if self.accum_dy.abs() >= SWIPE_WHEEL_THRESHOLD_PX {
            let step = if self.accum_dy > 0.0 { 1 } else { -1 };
            self.accum_dy = 0.0;
            self.awaiting_inertia_end = true;
            self.last_switch_at = Some(now);
            self.last_switch_dir = step;
            self.min_abs_since_switch = abs_dy;
            return step;
        }
        0
    }
}

/// Extracts compact, scannable keycap chips (`WASD`, `↑↓←→`, `Space`, `Mouse`, etc.) from an
/// item's `controls_hint` text so playable games and 3D worlds always display clear controls.
pub fn extract_keycap_chips(controls_hint: Option<&str>, is_game: bool, lang: &str) -> Vec<String> {
    let is_zh = lang.starts_with("zh");
    let mut chips: Vec<String> = Vec::new();
    let push_unique = |list: &mut Vec<String>, label: &str| {
        if list.len() < 5 && !list.iter().any(|x| x == label) {
            list.push(label.to_string());
        }
    };

    if let Some(raw) = controls_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw.to_ascii_lowercase();
        if lower.contains("wasd") {
            push_unique(&mut chips, "WASD");
        }
        if raw.contains("方向键")
            || lower.contains("arrow")
            || raw.contains("↑")
            || raw.contains("←")
        {
            push_unique(&mut chips, "↑↓←→");
        }
        if lower.contains("space") || raw.contains("空格") {
            push_unique(&mut chips, "Space");
        }
        if lower.contains("shift") {
            push_unique(&mut chips, "Shift");
        }
        if raw.contains("鼠标")
            || raw.contains("拖拽")
            || raw.contains("滑动")
            || lower.contains("mouse")
            || lower.contains("drag")
        {
            push_unique(&mut chips, if is_zh { "鼠标/拖拽" } else { "Mouse/Drag" });
        }
        if raw.contains("滚轮") || lower.contains("wheel") || lower.contains("zoom") {
            push_unique(&mut chips, if is_zh { "滚轮缩放" } else { "Zoom" });
        }
        if lower.contains("1-8") || lower.contains("1-9") {
            push_unique(&mut chips, if is_zh { "1-8 视角" } else { "1-8 Views" });
        }
        if raw.contains("T ") || lower.contains("keyt") || raw.contains("漫游") {
            push_unique(&mut chips, if is_zh { "T 漫游" } else { "T Tour" });
        }
    }

    if chips.is_empty() {
        if is_game {
            push_unique(&mut chips, "↑↓←→");
            push_unique(&mut chips, "WASD");
            push_unique(&mut chips, "Space");
            push_unique(&mut chips, if is_zh { "鼠标" } else { "Mouse" });
        } else {
            push_unique(&mut chips, if is_zh { "拖拽旋转" } else { "Drag Orbit" });
            push_unique(&mut chips, if is_zh { "滚轮缩放" } else { "Wheel Zoom" });
        }
    }
    chips
}

/// Deterministic dark cinematic accent pair `(accent_rgb, glow_rgba)` for instant cover cards
/// when a `.fapp` has no bundled `assets/cover.jpg`.
pub fn cover_card_accent_colors(item_id: &str, is_game: bool) -> (u32, u32) {
    let mut hash: u32 = 2_166_136_261;
    for b in item_id.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(16_777_619);
    }
    const GAME_PALETTE: &[(u32, u32)] = &[
        (0xFE2C55, 0xFE2C5530),
        (0x38BDF8, 0x38BDF82E),
        (0xA855F7, 0xA855F730),
        (0x10B981, 0x10B9812C),
        (0xF59E0B, 0xF59E0B2E),
    ];
    const WORLD_PALETTE: &[(u32, u32)] = &[
        (0x25F4EE, 0x25F4EE26),
        (0x6366F1, 0x6366F12E),
        (0x14B8A6, 0x14B8A62A),
        (0xEC4899, 0xEC48992C),
        (0x3B82F6, 0x3B82F62E),
    ];
    let pal = if is_game { GAME_PALETTE } else { WORLD_PALETTE };
    pal[(hash as usize) % pal.len()]
}

/// JavaScript command to cleanly suspend an outgoing pooled slide's rAF, WebAudio, and media.
pub const SCENE_SUSPEND_JS: &str = "try{if(window.__FABUSHI_SCENE_HOST__){if(typeof window.__FABUSHI_SCENE_HOST__.suspend==='function'){window.__FABUSHI_SCENE_HOST__.suspend();}else{window.__FABUSHI_SCENE_HOST__.command('suspend');}}}catch(_){}";

/// JavaScript command to focus window + primary `<canvas>` so keyboard events work zero-click.
pub const SCENE_FOCUS_JS: &str = "try{if(window.__FABUSHI_SCENE_HOST__&&typeof window.__FABUSHI_SCENE_HOST__.focus==='function'){window.__FABUSHI_SCENE_HOST__.focus();}else{window.focus();var c=document.querySelector('canvas');if(c){if(!c.hasAttribute('tabindex'))c.setAttribute('tabindex','0');c.focus({preventScroll:true});}}}catch(_){}";

/// JavaScript command to explicitly release WebGL GPU contexts right before evicting a pooled slide.
pub const SCENE_RELEASE_WEBGL_JS: &str = "try{if(window.__FABUSHI_SCENE_HOST__&&typeof window.__FABUSHI_SCENE_HOST__.suspend==='function'){window.__FABUSHI_SCENE_HOST__.suspend();}document.querySelectorAll('canvas').forEach(function(c){try{var g=c.getContext('webgl2')||c.getContext('webgl');var ext=g&&g.getExtension('WEBGL_lose_context');if(ext)ext.loseContext();}catch(_){}});}catch(_){}";

/// Builds the JS command to resume a pre-warmed slide with current mute, auto-tour, DPR, and focus.
pub fn build_scene_resume_and_focus_js_with_tour(
    muted: bool,
    dpr_mode: &str,
    auto_tour: bool,
) -> String {
    let resume_stmt = fabushi_harness::scenes::scene_resume_view_js(muted, auto_tour);
    let dpr_lit = serde_json::to_string(dpr_mode).unwrap_or_else(|_| "\"auto\"".to_string());
    format!(
        "try{{{resume_stmt};var h=window.__FABUSHI_SCENE_HOST__;if(h){{if(typeof h.setDprMode==='function')h.setDprMode({dpr_lit});if(typeof h.focus==='function')h.focus();}}else{{window.focus();}}}}catch(_){{}}"
    )
}

/// Builds the JS command to resume a pre-warmed slide with current mute & DPR settings and focus.
pub fn build_scene_resume_and_focus_js(muted: bool, dpr_mode: &str) -> String {
    build_scene_resume_and_focus_js_with_tour(muted, dpr_mode, true)
}

/// Builds the JS command to update adaptive DPR tier on the active slide.
pub fn build_scene_set_dpr_js(dpr_mode: &str) -> String {
    let dpr_lit = serde_json::to_string(dpr_mode).unwrap_or_else(|_| "\"auto\"".to_string());
    format!(
        "try{{var h=window.__FABUSHI_SCENE_HOST__;if(h&&typeof h.setDprMode==='function')h.setDprMode({dpr_lit});}}catch(_){{}}"
    )
}

/// Builds the JS command to apply mute state on the active slide via the Contract B queued bridge.
pub fn build_scene_set_muted_js(muted: bool) -> String {
    fabushi_harness::scenes::scene_set_muted_js(muted)
}

/// Appends runtime playback query params (`muted`, `preload`, `dpr`) to a loopback scene/.fapp URL.
pub fn append_loopback_runtime_params(
    base_url: &str,
    muted: bool,
    preload: bool,
    perf_tier: ScenePerfTier,
) -> String {
    let sep = if base_url.contains('?') { '&' } else { '?' };
    let muted_v = if muted { "1" } else { "0" };
    let preload_v = if preload { "1" } else { "0" };
    let dpr_v = perf_tier.as_dpr_param();
    format!("{base_url}{sep}muted={muted_v}&preload={preload_v}&dpr={dpr_v}")
}
