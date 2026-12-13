//! 3-Slot Live View Recycler Pool (`prev / active / next`), macOS Trackpad Inertia Physics,
//! Adaptive Performance Tiering, and Keycap Hint Parsing for Fabushi Swipe Feed ("刷一刷").

use std::time::Instant;

/// Maximum simultaneously warm live WebView / CEF tab slots (`N-1`, `N`, `N+1`).
pub const MAX_LIVE_POOL_SLOTS: usize = 3;

/// Cumulative vertical scroll threshold (in logical pixels) required to trigger one slide switch.
pub const SWIPE_WHEEL_THRESHOLD_PX: f32 = 40.0;

/// Minimum quiet gap (ms) after which a trackpad momentum gesture is considered finished.
pub const SWIPE_INERTIA_GAP_RESET_MS: u128 = 150;

/// Performance / devicePixelRatio tier passed to the loopback scene runtime (`?dpr=auto|turbo|crisp`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScenePerfTier {
    /// Smart adaptive cap (`1.5x` default on Retina, auto-steps down to `1.0x` below 45 FPS).
    #[default]
    Auto,
    /// Maximum FPS (`1.0x` DPR cap, 4x lower WebGL fragment shader load on Retina displays).
    Turbo,
    /// Native Retina clarity (`devicePixelRatio` uncapped).
    Crisp,
}

impl ScenePerfTier {
    pub const fn as_dpr_param(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Turbo => "turbo",
            Self::Crisp => "crisp",
        }
    }

    pub const fn next_cycle(self) -> Self {
        match self {
            Self::Auto => Self::Turbo,
            Self::Turbo => Self::Crisp,
            Self::Crisp => Self::Auto,
        }
    }

    pub fn localized_label(self, lang: &str) -> &'static str {
        let is_zh = lang.starts_with("zh");
        match (self, is_zh) {
            (Self::Auto, true) => "⚡ 流畅 1.5x",
            (Self::Auto, false) => "⚡ Auto 1.5x",
            (Self::Turbo, true) => "🚀 极速 1x",
            (Self::Turbo, false) => "🚀 Turbo 1x",
            (Self::Crisp, true) => "✨ 高清 2x",
            (Self::Crisp, false) => "✨ Crisp 2x",
        }
    }
}

/// Metadata tracked per warm slide in the 3-slot live stage pool.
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
    pub meta: PooledSlotMeta,
    pub handle: H,
}

/// Generic 3-slot (`prev / active / next`) LRU recycler pool for macOS `EmbeddedWkWebView`
/// instances and Linux/Windows `CefEngineHost` tab IDs (`u64`).
///
/// Keeping slots outside `[N-1, N, N+1]` evicted prevents WebGL VRAM exhaustion across 100+ swipes
/// while ensuring `N -> N+1` and `N -> N-1` switches are instant `<16ms` visibility flips.
#[derive(Debug)]
pub struct LiveStagePool<H> {
    slots: Vec<StageSlot<H>>,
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
        Self {
            slots: Vec::with_capacity(max_slots.max(1)),
            seq: 0,
            max_slots: max_slots.max(1),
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

    pub fn contains_item(&self, item_id: &str) -> bool {
        self.slots.iter().any(|s| s.meta.item_id == item_id)
    }

    pub fn get(&self, item_id: &str) -> Option<&StageSlot<H>> {
        self.slots.iter().find(|s| s.meta.item_id == item_id)
    }

    pub fn get_mut(&mut self, item_id: &str) -> Option<&mut StageSlot<H>> {
        self.slots.iter_mut().find(|s| s.meta.item_id == item_id)
    }

    pub fn is_warm_ready(&self, item_id: &str) -> bool {
        self.get(item_id).is_some_and(|s| s.meta.warm_ready)
    }

    /// Marks the pooled slot matching `slug` (case-insensitive) as `warm_ready = true`
    /// and returns its `item_id` when found.
    pub fn mark_warm_ready_by_slug(&mut self, slug: &str) -> Option<String> {
        let needle = slug.trim();
        if needle.is_empty() {
            return None;
        }
        for slot in &mut self.slots {
            if slot.meta.slug.eq_ignore_ascii_case(needle) {
                slot.meta.warm_ready = true;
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
        self.slots.push(StageSlot { meta, handle });
        evicted.extend(self.evict_outside(keep_ids));
        evicted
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

    /// Drains and returns all live slots (used when destroying or leaving workspace).
    pub fn evict_all(&mut self) -> Vec<StageSlot<H>> {
        std::mem::take(&mut self.slots)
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

/// Builds the JS command to resume a pre-warmed slide with current mute & DPR settings and focus.
pub fn build_scene_resume_and_focus_js(muted: bool, dpr_mode: &str) -> String {
    let muted_lit = if muted { "true" } else { "false" };
    let dpr_lit = serde_json::to_string(dpr_mode).unwrap_or_else(|_| "\"auto\"".to_string());
    format!(
        "try{{var h=window.__FABUSHI_SCENE_HOST__;if(h){{if(typeof h.setMuted==='function')h.setMuted({muted_lit});else h.command({mute_cmd});if(typeof h.setDprMode==='function')h.setDprMode({dpr_lit});if(typeof h.resumeView==='function')h.resumeView();else h.command('resume_view');if(typeof h.focus==='function')h.focus();}}else{{window.focus();}}}}catch(_){{}}",
        mute_cmd = if muted { "'mute'" } else { "'unmute'" }
    )
}

/// Builds the JS command to update adaptive DPR tier on the active slide.
pub fn build_scene_set_dpr_js(dpr_mode: &str) -> String {
    let dpr_lit = serde_json::to_string(dpr_mode).unwrap_or_else(|_| "\"auto\"".to_string());
    format!(
        "try{{var h=window.__FABUSHI_SCENE_HOST__;if(h&&typeof h.setDprMode==='function')h.setDprMode({dpr_lit});}}catch(_){{}}"
    )
}

/// Builds the JS command to apply mute state on the active slide.
pub fn build_scene_set_muted_js(muted: bool) -> String {
    let muted_lit = if muted { "true" } else { "false" };
    let cmd = if muted { "mute" } else { "unmute" };
    format!(
        "try{{var h=window.__FABUSHI_SCENE_HOST__;if(h){{if(typeof h.setMuted==='function')h.setMuted({muted_lit});else h.command('{cmd}');}}}}catch(_){{}}"
    )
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
