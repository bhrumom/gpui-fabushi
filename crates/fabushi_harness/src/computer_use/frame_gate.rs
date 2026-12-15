//! Frame-change gating, multi-layer coordinate staleness detection, post-stop fresh-frame
//! barriers, mid-stream replan filtering, screen-change-aware repeat breaking, and Private-mode
//! capture scope / pixel-leak enforcement for Fabushi Computer Use.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

pub const FRAME_GATE_COLS: usize = 256;
pub const FRAME_GATE_ROWS: usize = 160;
pub const DEFAULT_LUMA_THRESHOLD: u8 = 6;
pub const DEFAULT_HEARTBEAT_MS: u64 = 1_000;
pub const DEFAULT_STALE_MS: u64 = 1_500;
pub const DEFAULT_STALE_RADIUS_PX: i32 = 48;
pub const PATCH_HALF_RADIUS_PX: i32 = 8;
pub const DEFAULT_REPLAN_OWN_DISPATCH_COOLDOWN_MS: u64 = 1_000;
pub const DEFAULT_REPLAN_MIN_AREA_RATIO: f64 = 0.02;
pub const DEFAULT_PRIVATE_CROP_PAD_PT: f64 = 8.0;
pub const DEFAULT_PRIVATE_MASK_BLEED_PX: i32 = 6;
pub const DEFAULT_PRIVATE_LIT_LUMA: u8 = 24;
pub const DEFAULT_PRIVATE_MAX_LEAK_RATIO: f64 = 0.005;

const DEFAULT_HISTORY_CAPACITY: usize = 64;
const PATCH_CHANNEL_DIFF_THRESHOLD: u8 = 12;

/// Channel byte layout of 32-bit packed capture buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PixelChannelOrder {
    Bgra,
    Rgba,
}

/// Integer pixel rectangle `[x, y, w, h]` in frame-pixel coordinates (top-left origin).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FrameRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl FrameRect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn is_empty(self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub const fn area(self) -> u64 {
        if self.is_empty() { 0 } else { (self.w as u64).saturating_mul(self.h as u64) }
    }

    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.w)
    }

    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.h)
    }

    pub fn intersects_point_radius(self, px: i32, py: i32, radius_px: i32) -> bool {
        if self.is_empty() {
            return false;
        }
        let r = radius_px.max(0);
        px.saturating_add(r) >= self.x
            && px.saturating_sub(r) <= self.right()
            && py.saturating_add(r) >= self.y
            && py.saturating_sub(r) <= self.bottom()
    }

    pub fn padded_clamped(self, pad_px: i32, max_w: i32, max_h: i32) -> Self {
        let pad = pad_px.max(0);
        let (mw, mh) = (max_w.max(0), max_h.max(0));
        let x1 = self.x.saturating_sub(pad).clamp(0, mw);
        let y1 = self.y.saturating_sub(pad).clamp(0, mh);
        let x2 = self.right().saturating_add(pad).clamp(0, mw);
        let y2 = self.bottom().saturating_add(pad).clamp(0, mh);
        Self::new(x1, y1, (x2 - x1).max(0), (y2 - y1).max(0))
    }

    pub const fn contains_pixel(self, px: i32, py: i32) -> bool {
        !self.is_empty() && px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
}

/// Floating-point rectangle `[x, y, w, h]` in global display points (top-left origin).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct RectF64 {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl RectF64 {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(self) -> f64 { self.x + self.w }
    pub fn bottom(self) -> f64 { self.y + self.h }
    pub fn intersect(self, other: Self) -> Option<Self> {
        let (x1, y1) = (self.x.max(other.x), self.y.max(other.y));
        let (x2, y2) = (self.right().min(other.right()), self.bottom().min(other.bottom()));
        (x2 > x1 && y2 > y1).then(|| Self::new(x1, y1, x2 - x1, y2 - y1))
    }
}

/// Integer BT.601 luma `(29*B + 150*G + 77*R) >> 8`.
#[inline]
pub const fn bt601_luma(r: u8, g: u8, b: u8) -> u8 {
    (((b as u32) * 29 + (g as u32) * 150 + (r as u32) * 77) >> 8) as u8
}

/// Decision emitted by [`FrameGate`] for a newly captured frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FrameGateDecision {
    Changed { changed_rect: FrameRect, verified_t_ms: u64 },
    Heartbeat { verified_t_ms: u64 },
    Dropped { verified_t_ms: u64 },
}

impl FrameGateDecision {
    pub const fn verified_t_ms(self) -> u64 {
        match self {
            Self::Changed { verified_t_ms, .. }
            | Self::Heartbeat { verified_t_ms }
            | Self::Dropped { verified_t_ms } => verified_t_ms,
        }
    }

    pub const fn should_emit(self) -> bool {
        !matches!(self, Self::Dropped { .. })
    }

    pub const fn changed_rect(self) -> Option<FrameRect> {
        match self {
            Self::Changed { changed_rect, .. } => Some(changed_rect),
            Self::Heartbeat { .. } | Self::Dropped { .. } => None,
        }
    }
}

/// Dense 256x160 BT.601 cell-center luma change gate with a non-drifting baseline.
///
/// Updates `last_grid` ONLY when a change is reported so tiny successive edits accumulate instead
/// of vanishing into unchanged heartbeats.
#[derive(Debug, Clone)]
pub struct FrameGate {
    cols: usize,
    rows: usize,
    threshold: u8,
    heartbeat_ms: u64,
    last_grid: Option<Vec<u8>>,
    last_sent_ms: Option<u64>,
    last_verified_ms: Option<u64>,
}

impl Default for FrameGate {
    fn default() -> Self {
        Self::new(DEFAULT_LUMA_THRESHOLD, DEFAULT_HEARTBEAT_MS)
    }
}

impl FrameGate {
    pub fn new(threshold: u8, heartbeat_ms: u64) -> Self {
        Self::with_dimensions(FRAME_GATE_COLS, FRAME_GATE_ROWS, threshold, heartbeat_ms)
    }

    pub fn with_dimensions(cols: usize, rows: usize, threshold: u8, heartbeat_ms: u64) -> Self {
        Self {
            cols: cols.max(1),
            rows: rows.max(1),
            threshold,
            heartbeat_ms,
            last_grid: None,
            last_sent_ms: None,
            last_verified_ms: None,
        }
    }

    pub const fn verified_t_ms(&self) -> Option<u64> {
        self.last_verified_ms
    }

    pub fn reset(&mut self) {
        self.last_grid = None;
        self.last_sent_ms = None;
    }

    /// Samples a `cols x rows` cell-center BT.601 luma grid from a 4-byte-per-pixel buffer.
    pub fn sample_luma_grid(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        stride_bytes: usize,
        order: PixelChannelOrder,
    ) -> Result<Vec<u8>, String> {
        if width == 0 || height == 0 {
            return Err("frame_gate: frame dimensions must be non-zero".to_string());
        }
        let (w, h) = (width as usize, height as usize);
        let min_row = w.checked_mul(4).ok_or("frame_gate: row byte overflow")?;
        if stride_bytes < min_row {
            return Err(format!("frame_gate: stride {stride_bytes} < row size {min_row}"));
        }
        let req = stride_bytes
            .checked_mul(h - 1)
            .and_then(|v| v.checked_add(min_row))
            .ok_or("frame_gate: buffer length overflow")?;
        if bytes.len() < req {
            return Err(format!("frame_gate: buffer too short ({} < {req})", bytes.len()));
        }
        let xs: Vec<usize> = (0..self.cols)
            .map(|c| (((c * w) + (w / 2)) / self.cols).min(w - 1) * 4)
            .collect();
        let mut grid = vec![0u8; self.cols * self.rows];
        for r in 0..self.rows {
            let py = (((r * h) + (h / 2)) / self.rows).min(h - 1);
            let row_off = py * stride_bytes;
            let dst = r * self.cols;
            for (c, &px_off) in xs.iter().enumerate() {
                let idx = row_off + px_off;
                let (red, green, blue) = match order {
                    PixelChannelOrder::Bgra => (bytes[idx + 2], bytes[idx + 1], bytes[idx]),
                    PixelChannelOrder::Rgba => (bytes[idx], bytes[idx + 1], bytes[idx + 2]),
                };
                grid[dst + c] = bt601_luma(red, green, blue);
            }
        }
        Ok(grid)
    }

    /// Evaluates a pre-sampled luma grid against the non-drifting baseline.
    pub fn feed_grid(
        &mut self,
        grid: Vec<u8>,
        width: u32,
        height: u32,
        now_ms: u64,
    ) -> FrameGateDecision {
        self.last_verified_ms = Some(now_ms);
        let expected_len = self.cols * self.rows;
        let prev = match self.last_grid.as_ref() {
            Some(p) if p.len() == expected_len && grid.len() == expected_len => p,
            _ => {
                self.last_grid = Some(grid);
                self.last_sent_ms = Some(now_ms);
                return FrameGateDecision::Changed {
                    changed_rect: FrameRect::new(0, 0, width as i32, height as i32),
                    verified_t_ms: now_ms,
                };
            }
        };

        let (mut min_c, mut min_r) = (usize::MAX, usize::MAX);
        let (mut max_c, mut max_r) = (None::<usize>, None::<usize>);
        for (i, (&curr, &old)) in grid.iter().zip(prev.iter()).enumerate() {
            if curr.abs_diff(old) > self.threshold {
                let (r, c) = (i / self.cols, i % self.cols);
                min_c = min_c.min(c);
                min_r = min_r.min(r);
                max_c = Some(max_c.map_or(c, |m| m.max(c)));
                max_r = Some(max_r.map_or(r, |m| m.max(r)));
            }
        }

        if let (Some(mc), Some(mr)) = (max_c, max_r) {
            self.last_grid = Some(grid);
            self.last_sent_ms = Some(now_ms);
            let cw = (width as f64) / (self.cols as f64);
            let ch = (height as f64) / (self.rows as f64);
            let x = ((min_c as f64) * cw).floor() as i32;
            let y = ((min_r as f64) * ch).floor() as i32;
            let x2 = (((mc + 1) as f64) * cw).ceil().min(width as f64) as i32;
            let y2 = (((mr + 1) as f64) * ch).ceil().min(height as f64) as i32;
            return FrameGateDecision::Changed {
                changed_rect: FrameRect::new(x, y, (x2 - x).max(1), (y2 - y).max(1)),
                verified_t_ms: now_ms,
            };
        }

        let due = self.last_sent_ms.map_or(true, |last| now_ms.saturating_sub(last) >= self.heartbeat_ms);
        if due {
            self.last_sent_ms = Some(now_ms);
            FrameGateDecision::Heartbeat { verified_t_ms: now_ms }
        } else {
            FrameGateDecision::Dropped { verified_t_ms: now_ms }
        }
    }

    pub fn feed_pixels(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        stride_bytes: usize,
        order: PixelChannelOrder,
        now_ms: u64,
    ) -> Result<FrameGateDecision, String> {
        let grid = self.sample_luma_grid(bytes, width, height, stride_bytes, order)?;
        Ok(self.feed_grid(grid, width, height, now_ms))
    }
}

/// Metadata for one frame stored in [`FrameHistory`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameHistoryEntry {
    pub seq: u64,
    pub ts_ms: u64,
    pub verified_t_ms: u64,
    pub width: u32,
    pub height: u32,
    pub display_id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_rect: Option<FrameRect>,
    pub is_heartbeat: bool,
}

/// Structured reason a planned coordinate action was rejected as stale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum StaleTargetReason {
    LocalizedChange { newer_seq: u64, changed_rect: FrameRect },
    DisplayOrDimensionsChanged { newer_seq: u64 },
    PixelPatchChanged { changed_pixels: usize, checked_pixels: usize },
    UnknownChangeRegion { newer_seq: u64 },
}

/// Bounded ring of recent frames supporting localized ±48px staleness detection.
#[derive(Debug, Clone)]
pub struct FrameHistory {
    stale_ms: u64,
    radius_px: i32,
    capacity: usize,
    entries: VecDeque<FrameHistoryEntry>,
}

impl Default for FrameHistory {
    fn default() -> Self {
        Self::new(DEFAULT_STALE_MS, DEFAULT_STALE_RADIUS_PX, DEFAULT_HISTORY_CAPACITY)
    }
}

impl FrameHistory {
    pub fn new(stale_ms: u64, radius_px: i32, capacity: usize) -> Self {
        let cap = capacity.max(4);
        Self { stale_ms, radius_px: radius_px.max(0), capacity: cap, entries: VecDeque::with_capacity(cap) }
    }

    pub fn record(&mut self, entry: FrameHistoryEntry) {
        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    pub fn mark_verified(&mut self, now_ms: u64) {
        if let Some(last) = self.entries.back_mut() {
            last.verified_t_ms = last.verified_t_ms.max(now_ms);
        }
    }

    pub fn latest(&self) -> Option<&FrameHistoryEntry> {
        self.entries.back()
    }

    /// Checks whether a command planned against `(plan_seq, plan_ts_ms)` is stale at `now_ms`.
    pub fn is_localized_stale(
        &self,
        plan_seq: u64,
        plan_ts_ms: u64,
        now_ms: u64,
        target_point: Option<(i32, i32)>,
    ) -> Option<StaleTargetReason> {
        let base = self.entries.iter().find(|e| e.seq == plan_seq);
        let base_ts = base.map_or(plan_ts_ms, |e| e.ts_ms);
        if now_ms.saturating_sub(base_ts) <= self.stale_ms {
            return None;
        }
        for newer in self.entries.iter().filter(|e| e.seq > plan_seq) {
            if let Some(b) = base {
                if newer.display_id != b.display_id || newer.width != b.width || newer.height != b.height {
                    return Some(StaleTargetReason::DisplayOrDimensionsChanged { newer_seq: newer.seq });
                }
            }
            if newer.is_heartbeat {
                continue;
            }
            match newer.changed_rect {
                None => return Some(StaleTargetReason::UnknownChangeRegion { newer_seq: newer.seq }),
                Some(rect) if rect.is_empty() => continue,
                Some(rect) => {
                    let hit = target_point.map_or(true, |(px, py)| rect.intersects_point_radius(px, py, self.radius_px));
                    if hit {
                        return Some(StaleTargetReason::LocalizedChange { newer_seq: newer.seq, changed_rect: rect });
                    }
                }
            }
        }
        None
    }
}

/// Checks a 17x17 pixel patch (`center ± 8px`) between `plan_rgba` and `latest_rgba`.
pub fn is_patch_stale(
    plan_rgba: &[u8],
    latest_rgba: &[u8],
    w: u32,
    h: u32,
    center_x: i32,
    center_y: i32,
) -> Option<StaleTargetReason> {
    compare_rgba_region_stale(
        plan_rgba,
        latest_rgba,
        w,
        h,
        center_x.saturating_sub(PATCH_HALF_RADIUS_PX),
        center_y.saturating_sub(PATCH_HALF_RADIUS_PX),
        center_x.saturating_add(PATCH_HALF_RADIUS_PX),
        center_y.saturating_add(PATCH_HALF_RADIUS_PX),
    )
}

/// Checks the bounding box of a drag `(x1, y1) -> (x2, y2)` padded by ±8px between two RGBA frames.
pub fn is_drag_patch_stale(
    plan_rgba: &[u8],
    latest_rgba: &[u8],
    w: u32,
    h: u32,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
) -> Option<StaleTargetReason> {
    compare_rgba_region_stale(
        plan_rgba,
        latest_rgba,
        w,
        h,
        x1.min(x2).saturating_sub(PATCH_HALF_RADIUS_PX),
        y1.min(y2).saturating_sub(PATCH_HALF_RADIUS_PX),
        x1.max(x2).saturating_add(PATCH_HALF_RADIUS_PX),
        y1.max(y2).saturating_add(PATCH_HALF_RADIUS_PX),
    )
}

#[allow(clippy::too_many_arguments)]
fn compare_rgba_region_stale(
    plan_rgba: &[u8],
    latest_rgba: &[u8],
    w: u32,
    h: u32,
    min_x: i32,
    min_y: i32,
    max_x: i32,
    max_y: i32,
) -> Option<StaleTargetReason> {
    let Some(expected) = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)) else {
        return Some(StaleTargetReason::DisplayOrDimensionsChanged { newer_seq: 0 });
    };
    if w == 0 || h == 0 || plan_rgba.len() != expected || latest_rgba.len() != expected {
        return Some(StaleTargetReason::DisplayOrDimensionsChanged { newer_seq: 0 });
    }
    let (wi, hi) = (w as i32, h as i32);
    let (x1, y1) = (min_x.clamp(0, wi - 1), min_y.clamp(0, hi - 1));
    let (x2, y2) = (max_x.clamp(0, wi - 1), max_y.clamp(0, hi - 1));
    if x2 < x1 || y2 < y1 {
        return None;
    }
    let (mut checked, mut changed) = (0usize, 0usize);
    for y in y1..=y2 {
        let row = (y as usize) * (w as usize) * 4;
        for x in x1..=x2 {
            let i = row + (x as usize) * 4;
            checked += 1;
            let diff = plan_rgba[i]
                .abs_diff(latest_rgba[i])
                .max(plan_rgba[i + 1].abs_diff(latest_rgba[i + 1]))
                .max(plan_rgba[i + 2].abs_diff(latest_rgba[i + 2]));
            if diff > PATCH_CHANNEL_DIFF_THRESHOLD {
                changed += 1;
            }
        }
    }
    if checked > 0 && (changed >= 3 || changed.saturating_mul(100) >= checked.saturating_mul(2)) {
        Some(StaleTargetReason::PixelPatchChanged { changed_pixels: changed, checked_pixels: checked })
    } else {
        None
    }
}

/// Post-stop / post-takeover barrier requiring a strictly newer frame (`frame_ts_ms > fresh_after_ms`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreshFrameBarrier {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fresh_after_ms: Option<u64>,
}

impl FreshFrameBarrier {
    pub const fn new() -> Self { Self { fresh_after_ms: None } }
    pub fn arm(&mut self, stop_ts_ms: u64) {
        self.fresh_after_ms = Some(self.fresh_after_ms.map_or(stop_ts_ms, |p| p.max(stop_ts_ms)));
    }
    pub fn clear(&mut self) { self.fresh_after_ms = None; }
    pub const fn fresh_after_ms(&self) -> Option<u64> { self.fresh_after_ms }
    pub const fn is_armed(&self) -> bool { self.fresh_after_ms.is_some() }
    pub const fn accepts_frame(&self, frame_ts_ms: u64) -> bool {
        match self.fresh_after_ms { Some(cutoff) => frame_ts_ms > cutoff, None => true }
    }
    pub fn try_satisfy(&mut self, frame_ts_ms: u64) -> bool {
        if self.accepts_frame(frame_ts_ms) { self.fresh_after_ms = None; true } else { false }
    }
}

/// Decides whether an incoming frame change during streaming warrants interrupting to replan.
pub fn should_interrupt_for_replan(
    changed_rect: Option<FrameRect>,
    frame_w: u32,
    frame_h: u32,
    prev_win_count: usize,
    curr_win_count: usize,
    since_own_dispatch_ms: u64,
) -> bool {
    if since_own_dispatch_ms < DEFAULT_REPLAN_OWN_DISPATCH_COOLDOWN_MS {
        return false;
    }
    if prev_win_count != curr_win_count {
        return true;
    }
    let total = (frame_w as u64).saturating_mul(frame_h as u64);
    if total == 0 {
        return false;
    }
    changed_rect
        .filter(|r| !r.is_empty())
        .map_or(false, |r| (r.area() as f64) / (total as f64) >= DEFAULT_REPLAN_MIN_AREA_RATIO)
}

/// Verdict emitted by [`ScreenAwareRepeatBreaker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RepeatBreakerOutcome {
    Proceed,
    WarnRepeat { streak: u32 },
    Stuck { streak: u32 },
}

/// Loop breaker that warns on strike 2 and exits `Stuck` on strike 3 ONLY when `ring_changes` did
/// not increase (resets cleanly whenever the screen changes).
#[derive(Debug, Clone, Default)]
pub struct ScreenAwareRepeatBreaker {
    last_signature: Option<String>,
    last_ring_changes: u64,
    streak: u32,
}

impl ScreenAwareRepeatBreaker {
    pub fn new() -> Self { Self::default() }
    pub fn reset(&mut self) {
        self.last_signature = None;
        self.last_ring_changes = 0;
        self.streak = 0;
    }
    pub const fn current_streak(&self) -> u32 { self.streak }

    pub fn observe_mutating_turn(&mut self, action_signature: &str, current_ring_changes: u64) -> RepeatBreakerOutcome {
        let same_sig = self.last_signature.as_deref() == Some(action_signature);
        if same_sig && current_ring_changes <= self.last_ring_changes {
            self.streak = self.streak.saturating_add(1);
            if self.streak >= 3 {
                RepeatBreakerOutcome::Stuck { streak: self.streak }
            } else if self.streak == 2 {
                RepeatBreakerOutcome::WarnRepeat { streak: self.streak }
            } else {
                RepeatBreakerOutcome::Proceed
            }
        } else {
            self.last_signature = Some(action_signature.to_string());
            self.last_ring_changes = current_ring_changes;
            self.streak = 1;
            RepeatBreakerOutcome::Proceed
        }
    }
}

/// Process instance identity binding Private-mode capture to one exact PID + OS start time.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TargetProcessBinding {
    pub pid: u32,
    pub process_start_time_us: u64,
    pub app_name: String,
}

impl TargetProcessBinding {
    pub const fn matches_process(&self, pid: u32, start_time_us: u64) -> bool {
        self.pid == pid && self.process_start_time_us == start_time_us
    }
}

/// Planned Private-mode crop region and retained window rectangles in global display points.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureScopePlan {
    pub region: RectF64,
    pub keep_rects: Vec<RectF64>,
}

/// Computes the padded bounding box of the target app's on-screen windows clipped to `display_rect`.
/// Fails closed (`None`) if zero valid windows (`>= 8x8 pt`) appear on `display_rect`.
pub fn plan_private_capture_crop(
    window_rects: &[RectF64],
    display_rect: RectF64,
    pad_pt: f64,
) -> Option<CaptureScopePlan> {
    let pad = pad_pt.max(0.0);
    let mut keep_rects = Vec::new();
    let (mut x1, mut y1, mut x2, mut y2) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &win in window_rects {
        if win.w < 8.0 || win.h < 8.0 { continue; }
        if let Some(c) = win.intersect(display_rect) {
            if c.w < 8.0 || c.h < 8.0 { continue; }
            x1 = x1.min(c.x);
            y1 = y1.min(c.y);
            x2 = x2.max(c.right());
            y2 = y2.max(c.bottom());
            keep_rects.push(c);
        }
    }
    if keep_rects.is_empty() || !x1.is_finite() {
        return None;
    }
    let cx1 = (x1 - pad).floor().max(display_rect.x);
    let cy1 = (y1 - pad).floor().max(display_rect.y);
    let cx2 = (x2 + pad).ceil().min(display_rect.right());
    let cy2 = (y2 + pad).ceil().min(display_rect.bottom());
    if cx2 - cx1 < 16.0 || cy2 - cy1 < 16.0 {
        return None;
    }
    Some(CaptureScopePlan { region: RectF64::new(cx1, cy1, cx2 - cx1, cy2 - cy1), keep_rects })
}

/// Verdict returned by [`PrivateFrameGuard::verify_private_frame_mask`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum PrivateMaskVerdict {
    Clean { leak_ratio: f64 },
    LeakTripped { leak_ratio: f64, leaked_pixels: usize, total_outside_pixels: usize },
    AlreadyTripped,
}

/// Fail-closed latching guard enforcing Private-mode process binding and non-target black masking.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivateFrameGuard {
    binding: TargetProcessBinding,
    tripped: bool,
    lit_luma_threshold: u8,
    max_leak_ratio: f64,
}

impl PrivateFrameGuard {
    pub fn new(binding: TargetProcessBinding) -> Self {
        Self {
            binding,
            tripped: false,
            lit_luma_threshold: DEFAULT_PRIVATE_LIT_LUMA,
            max_leak_ratio: DEFAULT_PRIVATE_MAX_LEAK_RATIO,
        }
    }

    pub const fn is_tripped(&self) -> bool { self.tripped }
    pub fn binding(&self) -> &TargetProcessBinding { &self.binding }

    pub fn verify_process_still_bound(&mut self, current: Option<(u32, u64)>) -> bool {
        if self.tripped { return false; }
        match current {
            Some((pid, start_us)) if self.binding.matches_process(pid, start_us) => true,
            _ => { self.tripped = true; false }
        }
    }

    /// Latches `tripped = true` if lit pixels (`luma > 24`) outside `allowed_rects` (padded by
    /// `bleed_pad_px`) exceed 0.5% of total frame pixels.
    pub fn verify_private_frame_mask(
        &mut self,
        rgba: &[u8],
        w: u32,
        h: u32,
        allowed_rects: &[FrameRect],
        bleed_pad_px: i32,
    ) -> PrivateMaskVerdict {
        if self.tripped {
            return PrivateMaskVerdict::AlreadyTripped;
        }
        let total = match (w as usize).checked_mul(h as usize) {
            Some(n) if n > 0 => n,
            _ => {
                self.tripped = true;
                return PrivateMaskVerdict::LeakTripped { leak_ratio: 1.0, leaked_pixels: 0, total_outside_pixels: 0 };
            }
        };
        let expected_bytes = total.checked_mul(4);
        let padded: Vec<FrameRect> = allowed_rects
            .iter()
            .filter(|r| !r.is_empty())
            .map(|r| r.padded_clamped(bleed_pad_px, w as i32, h as i32))
            .filter(|r| !r.is_empty())
            .collect();
        if expected_bytes.map_or(true, |b| rgba.len() < b) || padded.is_empty() {
            self.tripped = true;
            return PrivateMaskVerdict::LeakTripped { leak_ratio: 1.0, leaked_pixels: total, total_outside_pixels: total };
        }
        let (mut leaked, mut outside) = (0usize, 0usize);
        for y in 0..h as i32 {
            let row = (y as usize) * (w as usize) * 4;
            for x in 0..w as i32 {
                if padded.iter().any(|r| r.contains_pixel(x, y)) { continue; }
                outside += 1;
                let idx = row + (x as usize) * 4;
                if bt601_luma(rgba[idx], rgba[idx + 1], rgba[idx + 2]) > self.lit_luma_threshold {
                    leaked += 1;
                }
            }
        }
        let leak_ratio = (leaked as f64) / (total as f64);
        if leak_ratio > self.max_leak_ratio {
            self.tripped = true;
            PrivateMaskVerdict::LeakTripped { leak_ratio, leaked_pixels: leaked, total_outside_pixels: outside }
        } else {
            PrivateMaskVerdict::Clean { leak_ratio }
        }
    }
}
