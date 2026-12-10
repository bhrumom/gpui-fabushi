//! 120Hz Living Agent Cursor Physics Planner (clean-room MIT Rust).
//!
//! Plans smooth, deterministic, human-legible pointer trajectories across 6 styles
//! (`signature_arc`, `spring_settle`, `magnetic`, `comet_swoop`, `adaptive`, `classic`)
//! and 7 timing modes (including Fitts' Law `150 + 120 * log2(D / W + 1)` ms),
//! plus a continuous 4-second living idle float (`±3.3pt` sway, `±3.9pt` bob, `±2.5°` tilt)
//! that eases smoothly to exact `0.0` before clicks/drags/typing so the pointer hotspot
//! stays pixel-accurate. Also computes heading rotation, 28pt soft radial halo, comet trail
//! segments anchored 16pt behind the tip, click ripple, click squish, and transient key-combo
//! chip opacity.

use gpui_telegram_proto::CursorMotionStyle;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

/// Canonical pre-sampled trajectory refresh rate (Hz).
pub const MOTION_SAMPLE_HZ: f64 = 120.0;
/// Soft radial halo diameter in logical points.
pub const DEFAULT_HALO_DIAMETER_PT: f64 = 28.0;
/// Soft radial halo center opacity (11%).
pub const DEFAULT_HALO_CENTER_ALPHA: f32 = 0.11;
/// Distance behind the pointer tip where the comet trail anchors (pt).
pub const COMET_TRAIL_ANCHOR_OFFSET_PT: f64 = 16.0;
/// Idle float loop period (4 seconds).
pub const IDLE_FLOAT_PERIOD_SEC: f64 = 4.0;
/// Maximum horizontal sway amplitude during idle float (pt).
pub const IDLE_FLOAT_SWAY_PT: f64 = 3.3;
/// Maximum vertical bob amplitude during idle float (pt).
pub const IDLE_FLOAT_BOB_PT: f64 = 3.9;
/// Maximum tilt amplitude during idle float (degrees).
pub const IDLE_FLOAT_TILT_DEG: f64 = 2.5;

/// 2D point in logical desktop coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Pt {
    pub x: f64,
    pub y: f64,
}

impl Pt {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn distance_to(self, other: Self) -> f64 {
        ((other.x - self.x).powi(2) + (other.y - self.y).powi(2)).sqrt()
    }
}

/// Duration model controlling how move time scales with distance and target size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MotionTiming {
    /// Style's own timing with a 600ms smooth floor on short hops (default).
    #[default]
    Steady,
    /// Style's native distance-scaled timing.
    Native,
    /// Fitts' Law (`150 + 120 * log2(D / W + 1)` ms, clamped `300..=1000` ms).
    Fitts,
    /// Style timing with a 450ms floor on short hops.
    Relaxed,
    /// Style timing with a 750ms floor on short hops.
    Calm,
    /// Deliberate Fitts' Law (`400 + 120 * log2(D / W + 1)` ms, clamped `450..=1300` ms).
    Deliberate,
    /// Fixed wall-clock glide duration (ms; 0 falls back to 1430ms).
    Fixed { duration_ms: u32 },
}

/// Visual motion effect toggles for a planned cursor trajectory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MotionEffectFlags {
    pub float_enabled: bool,
    pub halo_enabled: bool,
    pub heading_rotation: bool,
    pub trail: bool,
    pub speed_glow: bool,
    pub click_ripple: bool,
    pub click_squish: bool,
    pub reduced_motion: bool,
}

impl Default for MotionEffectFlags {
    fn default() -> Self {
        Self {
            float_enabled: true,
            halo_enabled: true,
            heading_rotation: true,
            trail: false,
            speed_glow: false,
            click_ripple: true,
            click_squish: true,
            reduced_motion: false,
        }
    }
}

/// Configuration for planning a single cursor trajectory.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MotionParams {
    pub style: CursorMotionStyle,
    pub timing: MotionTiming,
    pub effects: MotionEffectFlags,
    /// Arc curvature magnitude (`0.0..=0.6`, default `0.24`).
    pub arc_size: f64,
}

impl Default for MotionParams {
    fn default() -> Self {
        Self {
            style: CursorMotionStyle::SignatureArc,
            timing: MotionTiming::Steady,
            effects: MotionEffectFlags::default(),
            arc_size: 0.24,
        }
    }
}

/// Input endpoints and optional target rect for [`plan_move`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MoveRequest {
    pub from: Pt,
    pub to: Pt,
    /// Optional target element rect `[x, y, width, height]` used by Fitts' Law timing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_rect: Option<[f64; 4]>,
    /// Deterministic seed controlling arc side polarity for reproducible glides.
    #[serde(default)]
    pub seed: String,
    /// Whether this move leads directly into a click/press (enables squish + ripple).
    #[serde(default)]
    pub ends_with_click: bool,
}

impl MoveRequest {
    pub fn new(from: Pt, to: Pt) -> Self {
        Self {
            from,
            to,
            target_rect: None,
            seed: String::new(),
            ends_with_click: false,
        }
    }
}

/// One 120Hz sampled cursor pose along a planned trajectory.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CursorSample {
    pub t_sec: f64,
    pub x: f64,
    pub y: f64,
    /// Pointer tilt/heading offset in radians (`0.0` = upright system pointer).
    pub heading_rad: f64,
    /// Instantaneous pointer speed in logical pt/s.
    pub speed_pt_s: f64,
    /// Uniform pointer scale multiplier (`< 1.0` during click squish).
    pub squish_scale: f32,
}

/// Continuous living idle float displacement in logical points & radians.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct IdleFloatOffset {
    pub dx_pt: f64,
    pub dy_pt: f64,
    pub tilt_rad: f64,
}

/// One stroked comet trail segment drawn beneath the cursor body.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TrailSegment {
    pub a: Pt,
    pub b: Pt,
    pub width_pt: f32,
    pub alpha: f32,
}

/// Per-frame visual effect geometry computed for rendering the living Agent cursor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CursorEffectFrame {
    pub sample: CursorSample,
    pub float_offset: IdleFloatOffset,
    pub halo_radius_pt: f32,
    pub halo_alpha: f32,
    pub speed_glow_alpha: f32,
    pub ripple_progress: f32,
    pub squish_scale: f32,
    pub trail: Vec<TrailSegment>,
}

/// Pre-planned 120Hz cursor trajectory ready for frame-rate-independent playback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedTrajectory {
    pub style: CursorMotionStyle,
    pub arrival_t: f64,
    pub duration_t: f64,
    pub samples: Vec<CursorSample>,
    pub trail_enabled: bool,
    pub ends_with_click: bool,
}

impl PlannedTrajectory {
    pub fn duration(&self) -> f64 {
        self.duration_t
    }

    /// Samples the planned trajectory at arbitrary time `t_sec` using linear interpolation.
    pub fn sample_at(&self, t_sec: f64) -> CursorSample {
        if self.samples.is_empty() {
            return CursorSample {
                t_sec: 0.0,
                x: 0.0,
                y: 0.0,
                heading_rad: 0.0,
                speed_pt_s: 0.0,
                squish_scale: 1.0,
            };
        }
        if t_sec <= 0.0 || self.samples.len() == 1 {
            return self.samples[0];
        }
        let last = self.samples[self.samples.len() - 1];
        if t_sec >= self.duration_t {
            return last;
        }
        let fidx = (t_sec * MOTION_SAMPLE_HZ).clamp(0.0, (self.samples.len() - 1) as f64);
        let lo = fidx.floor() as usize;
        let hi = (lo + 1).min(self.samples.len() - 1);
        let frac = fidx - (lo as f64);
        let a = self.samples[lo];
        let b = self.samples[hi];
        CursorSample {
            t_sec,
            x: a.x + (b.x - a.x) * frac,
            y: a.y + (b.y - a.y) * frac,
            heading_rad: a.heading_rad + (b.heading_rad - a.heading_rad) * frac,
            speed_pt_s: a.speed_pt_s + (b.speed_pt_s - a.speed_pt_s) * frac,
            squish_scale: a.squish_scale + (b.squish_scale - a.squish_scale) * (frac as f32),
        }
    }

    /// Computes complete visual effect geometry (halo, comet trail, click squish, ripple, float)
    /// at elapsed trajectory time `t_sec` and independent global `float_clock_sec`.
    pub fn effect_frame_at(
        &self,
        t_sec: f64,
        float_clock_sec: f64,
        effects: MotionEffectFlags,
    ) -> CursorEffectFrame {
        let sample = self.sample_at(t_sec);
        let click_proximity = if self.ends_with_click && self.arrival_t > 0.0 {
            let dist_to_arrival = (self.arrival_t - t_sec).abs();
            // Ease float to EXACT 0.0 across a 180ms window around click impact.
            (1.0 - (dist_to_arrival / 0.18).clamp(0.0, 1.0)).powi(2)
        } else {
            0.0
        };
        let float_offset = if effects.reduced_motion || !effects.float_enabled {
            IdleFloatOffset::default()
        } else {
            idle_float_offset(float_clock_sec, click_proximity)
        };

        let halo_radius_pt = if effects.halo_enabled {
            (DEFAULT_HALO_DIAMETER_PT * 0.5) as f32
        } else {
            0.0
        };
        let halo_alpha = if effects.halo_enabled {
            DEFAULT_HALO_CENTER_ALPHA
        } else {
            0.0
        };

        let speed_glow_alpha = if !effects.reduced_motion && effects.speed_glow {
            ((sample.speed_pt_s / 1400.0).clamp(0.0, 1.0) * 0.38) as f32
        } else {
            0.0
        };

        let ripple_progress = if !effects.reduced_motion
            && effects.click_ripple
            && self.ends_with_click
            && t_sec >= self.arrival_t
        {
            ((t_sec - self.arrival_t) / 0.36).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };

        let squish_scale = if !effects.reduced_motion && effects.click_squish && self.ends_with_click {
            click_squish_scale(t_sec - self.arrival_t)
        } else {
            1.0
        };

        let mut trail = Vec::new();
        if !effects.reduced_motion && (effects.trail || self.trail_enabled) && self.samples.len() > 2 {
            let trail_window = 0.22;
            let segments = 10usize;
            for i in 0..segments {
                let u0 = i as f64 / segments as f64;
                let u1 = (i + 1) as f64 / segments as f64;
                let s0 = self.sample_at((t_sec - u0 * trail_window).max(0.0));
                let s1 = self.sample_at((t_sec - u1 * trail_window).max(0.0));
                let a = anchor_behind_pointer(s0.x, s0.y, s0.heading_rad);
                let b = anchor_behind_pointer(s1.x, s1.y, s1.heading_rad);
                if a.distance_to(b) > 0.25 {
                    let fade = (1.0 - u0) as f32;
                    trail.push(TrailSegment {
                        a,
                        b,
                        width_pt: (2.0 + 5.5 * fade).max(1.5),
                        alpha: fade * fade * 0.42,
                    });
                }
            }
        }

        CursorEffectFrame {
            sample,
            float_offset,
            halo_radius_pt,
            halo_alpha,
            speed_glow_alpha,
            ripple_progress,
            squish_scale,
            trail,
        }
    }
}

/// Computes Fitts' Law move duration in milliseconds (`a + b * log2(D / W + 1)`).
pub fn fitts_duration_ms(
    distance_pt: f64,
    target_width_pt: f64,
    a_ms: f64,
    b_ms: f64,
    min_ms: f64,
    max_ms: f64,
) -> f64 {
    let w = target_width_pt.max(12.0);
    let d = distance_pt.max(0.0);
    (a_ms + b_ms * (d / w + 1.0).log2()).clamp(min_ms, max_ms)
}

/// Computes the 4-second living idle float offset, easing smoothly to exact `0.0`
/// as `click_proximity_01` approaches `1.0` so click hotspots remain pixel-accurate.
pub fn idle_float_offset(clock_sec: f64, click_proximity_01: f64) -> IdleFloatOffset {
    let damp = 1.0 - click_proximity_01.clamp(0.0, 1.0);
    if damp <= 1e-6 {
        return IdleFloatOffset::default();
    }
    let phase = (clock_sec / IDLE_FLOAT_PERIOD_SEC) * 2.0 * PI;
    let dx_pt = IDLE_FLOAT_SWAY_PT * phase.sin() * damp;
    let dy_pt = IDLE_FLOAT_BOB_PT * (2.0 * phase).sin() * damp;
    let tilt_rad = (IDLE_FLOAT_TILT_DEG * PI / 180.0) * phase.cos() * damp;
    IdleFloatOffset {
        dx_pt,
        dy_pt,
        tilt_rad,
    }
}

/// Computes the comet trail anchor point 16pt behind the pointer tip along the pointer axis.
pub fn anchor_behind_pointer(tip_x: f64, tip_y: f64, heading_rad: f64) -> Pt {
    // Default arrow shaft points down-right (~55 deg from +X); rotate by heading_rad.
    let axis = 0.96 + heading_rad;
    Pt::new(
        tip_x + COMET_TRAIL_ANCHOR_OFFSET_PT * axis.cos(),
        tip_y + COMET_TRAIL_ANCHOR_OFFSET_PT * axis.sin(),
    )
}

/// Computes brief click-squish pointer scale (`1.0 -> 0.84 -> 1.03 -> 1.0`) over 180ms after click.
pub fn click_squish_scale(since_click_sec: f64) -> f32 {
    if since_click_sec < 0.0 || since_click_sec > 0.20 {
        return 1.0;
    }
    let u = since_click_sec / 0.20;
    let wave = -0.16 * (PI * u).sin() * (-4.5 * u).exp()
        + 0.04 * (2.0 * PI * u).sin() * (-5.0 * u).exp();
    (1.0 + wave).clamp(0.80, 1.08) as f32
}

/// Computes opacity (`0.0..=1.0`) of a transient key-combo HUD chip (`⌘C`, `Return`, etc.):
/// 100ms lead-in delay -> 500ms full hold -> 400ms smooth fade-out (~1.0s total).
pub fn key_combo_chip_alpha(elapsed_ms: u64) -> f32 {
    if elapsed_ms < 100 {
        0.0
    } else if elapsed_ms <= 600 {
        1.0
    } else if elapsed_ms < 1000 {
        1.0 - ((elapsed_ms - 600) as f32 / 400.0)
    } else {
        0.0
    }
}

/// Formats a keyboard action & modifiers into a compact human-legible HUD key chip (e.g. `⌘C`).
pub fn format_key_combo_chip(key: &str, modifiers: &[String]) -> String {
    let mut parts = Vec::with_capacity(modifiers.len() + 1);
    for m in modifiers {
        let lower = m.trim().to_ascii_lowercase();
        let sym = match lower.as_str() {
            "cmd" | "command" | "meta" | "super" => "⌘",
            "ctrl" | "control" => "⌃",
            "alt" | "option" => "⌥",
            "shift" => "⇧",
            other if !other.is_empty() => other,
            _ => continue,
        };
        if !parts.iter().any(|p| p == sym) {
            parts.push(sym.to_string());
        }
    }
    let trimmed = key.trim();
    let key_label = match trimmed.to_ascii_lowercase().as_str() {
        "return" | "enter" => "↩".to_string(),
        "escape" | "esc" => "⎋".to_string(),
        "tab" => "⇥".to_string(),
        "backspace" => "⌫".to_string(),
        "delete" => "⌦".to_string(),
        "space" | " " => "Space".to_string(),
        "up" | "arrowup" => "↑".to_string(),
        "down" | "arrowdown" => "↓".to_string(),
        "left" | "arrowleft" => "←".to_string(),
        "right" | "arrowright" => "→".to_string(),
        _ if trimmed.chars().count() == 1 => trimmed.to_ascii_uppercase(),
        _ => trimmed.to_string(),
    };
    if !key_label.is_empty() {
        parts.push(key_label);
    }
    parts.join("")
}

/// Plans a 120Hz cursor trajectory from `request.from` to `request.to`.
pub fn plan_move(params: &MotionParams, request: &MoveRequest) -> PlannedTrajectory {
    let dist = request.from.distance_to(request.to);
    if params.effects.reduced_motion || dist < 1.0 {
        return PlannedTrajectory {
            style: params.style,
            arrival_t: 0.0,
            duration_t: 0.0,
            samples: vec![CursorSample {
                t_sec: 0.0,
                x: request.to.x,
                y: request.to.y,
                heading_rad: 0.0,
                speed_pt_s: 0.0,
                squish_scale: 1.0,
            }],
            trail_enabled: false,
            ends_with_click: request.ends_with_click,
        };
    }

    let target_w = request
        .target_rect
        .map(|r| r[2].abs().min(r[3].abs()).max(16.0))
        .unwrap_or(48.0);

    let effective_style = match params.style {
        CursorMotionStyle::Adaptive => {
            if target_w < 36.0 && dist < 240.0 {
                CursorMotionStyle::Magnetic
            } else if dist > 480.0 {
                CursorMotionStyle::CometSwoop
            } else {
                CursorMotionStyle::SignatureArc
            }
        }
        other => other,
    };

    let base_ms = fitts_duration_ms(dist, target_w, 150.0, 120.0, 260.0, 920.0);
    let move_ms = match params.timing {
        MotionTiming::Native => base_ms,
        MotionTiming::Fitts => fitts_duration_ms(dist, target_w, 150.0, 120.0, 300.0, 1000.0),
        MotionTiming::Deliberate => fitts_duration_ms(dist, target_w, 400.0, 120.0, 450.0, 1300.0),
        MotionTiming::Relaxed => base_ms.max(450.0),
        MotionTiming::Steady => base_ms.max(600.0),
        MotionTiming::Calm => base_ms.max(750.0),
        MotionTiming::Fixed { duration_ms } => {
            if duration_ms == 0 {
                1430.0
            } else {
                f64::from(duration_ms.clamp(80, 5_000))
            }
        }
    };

    let arrival_t = move_ms / 1000.0;
    let settle_extra = match effective_style {
        CursorMotionStyle::SpringSettle => 0.14,
        CursorMotionStyle::SignatureArc => 0.06,
        _ => 0.0,
    };
    let duration_t = arrival_t + settle_extra;
    let step_count = ((duration_t * MOTION_SAMPLE_HZ).ceil() as usize).max(2);

    let dx = request.to.x - request.from.x;
    let dy = request.to.y - request.from.y;
    let nx = -dy / dist;
    let ny = dx / dist;
    let polarity = if seed_polarity(&request.seed, request.from, request.to) {
        1.0
    } else {
        -1.0
    };
    let arc_scale = match effective_style {
        CursorMotionStyle::Classic => 0.05,
        CursorMotionStyle::CometSwoop => (params.arc_size * 1.45).clamp(0.08, 0.55),
        CursorMotionStyle::Magnetic => (params.arc_size * 0.70).clamp(0.04, 0.35),
        _ => params.arc_size.clamp(0.0, 0.55),
    };
    let bend = dist * arc_scale * polarity;
    let c1 = Pt::new(
        request.from.x + dx * 0.25 + nx * bend,
        request.from.y + dy * 0.25 + ny * bend,
    );
    let c2 = Pt::new(
        request.from.x + dx * 0.78 + nx * (bend * 0.45),
        request.from.y + dy * 0.78 + ny * (bend * 0.45),
    );

    let mut samples: Vec<CursorSample> = Vec::with_capacity(step_count + 1);
    for i in 0..=step_count {
        let t_sec = (i as f64 / MOTION_SAMPLE_HZ).min(duration_t);
        let u = (t_sec / arrival_t.max(1e-6)).clamp(0.0, 1.0);
        let s = ease_progress(effective_style, u);
        let mut pt = cubic_bezier_pt(request.from, c1, c2, request.to, s);

        if t_sec > arrival_t && settle_extra > 0.0 {
            let su = ((t_sec - arrival_t) / settle_extra).clamp(0.0, 1.0);
            let damp = (-5.5 * su).exp();
            let amp = match effective_style {
                CursorMotionStyle::SpringSettle => (dist * 0.025).min(6.0),
                _ => (dist * 0.012).min(3.0),
            };
            let osc = amp * damp * (su * 2.0 * PI).sin();
            pt.x += (dx / dist) * osc;
            pt.y += (dy / dist) * osc;
        }

        let (speed_pt_s, heading_rad) = if i == 0 {
            (0.0, 0.0)
        } else {
            let prev = samples[i - 1];
            let dt = (t_sec - prev.t_sec).max(1.0 / MOTION_SAMPLE_HZ);
            let vx = (pt.x - prev.x) / dt;
            let vy = (pt.y - prev.y) / dt;
            let spd = (vx * vx + vy * vy).sqrt();
            // Heading tilts gently along path on moves >= 40pt, returning upright before arrival.
            let heading = if params.effects.heading_rotation && dist >= 40.0 && u < 0.92 {
                let envelope = (PI * (u / 0.92)).sin();
                let max_tilt = 0.48; // ~27.5 deg
                (vy.atan2(vx).sin() * max_tilt * envelope).clamp(-max_tilt, max_tilt)
            } else {
                0.0
            };
            (spd, heading)
        };

        let squish_scale = if request.ends_with_click && params.effects.click_squish {
            click_squish_scale(t_sec - arrival_t)
        } else {
            1.0
        };

        samples.push(CursorSample {
            t_sec,
            x: pt.x,
            y: pt.y,
            heading_rad,
            speed_pt_s,
            squish_scale,
        });
    }

    // Ensure final sample lands on exact target pixel with upright pose.
    if let Some(last) = samples.last_mut() {
        last.x = request.to.x;
        last.y = request.to.y;
        last.heading_rad = 0.0;
        last.squish_scale = 1.0;
    }

    PlannedTrajectory {
        style: effective_style,
        arrival_t,
        duration_t,
        samples,
        trail_enabled: params.effects.trail || effective_style == CursorMotionStyle::CometSwoop,
        ends_with_click: request.ends_with_click,
    }
}

fn ease_progress(style: CursorMotionStyle, u: f64) -> f64 {
    let t = u.clamp(0.0, 1.0);
    match style {
        CursorMotionStyle::Magnetic => {
            // Fast approach, slow precision magnetic pull into target center.
            1.0 - (1.0 - t).powi(3)
        }
        CursorMotionStyle::CometSwoop => {
            // Smooth min-jerk S-curve with energetic mid-flight sweep.
            let t2 = t * t;
            let t3 = t2 * t;
            t3 * (10.0 - 15.0 * t + 6.0 * t2)
        }
        CursorMotionStyle::Classic => 0.5 - 0.5 * (PI * t).cos(),
        _ => {
            // Smooth cubic in-out biased slightly brisker on departure.
            if t < 0.5 {
                4.0 * t * t * t
            } else {
                1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
            }
        }
    }
}

fn cubic_bezier_pt(p0: Pt, p1: Pt, p2: Pt, p3: Pt, t: f64) -> Pt {
    let u = 1.0 - t;
    let tt = t * t;
    let uu = u * u;
    let uuu = uu * u;
    let ttt = tt * t;
    Pt::new(
        uuu * p0.x + 3.0 * uu * t * p1.x + 3.0 * u * tt * p2.x + ttt * p3.x,
        uuu * p0.y + 3.0 * uu * t * p1.y + 3.0 * u * tt * p2.y + ttt * p3.y,
    )
}

fn seed_polarity(seed: &str, from: Pt, to: Pt) -> bool {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in seed.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h ^= (from.x.to_bits()).wrapping_add(to.y.to_bits());
    (h & 1) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_six_motion_styles_land_precisely_and_respect_arrival_time() {
        for style in CursorMotionStyle::ALL {
            let params = MotionParams {
                style,
                timing: MotionTiming::Fitts,
                ..Default::default()
            };
            let req = MoveRequest {
                from: Pt::new(100.0, 120.0),
                to: Pt::new(720.0, 480.0),
                target_rect: Some([680.0, 460.0, 80.0, 40.0]),
                seed: "sess-demo|1".to_string(),
                ends_with_click: true,
            };
            let traj = plan_move(&params, &req);
            assert!(traj.arrival_t <= traj.duration());
            assert!(traj.samples.len() >= 30);
            let start = traj.sample_at(0.0);
            assert!((start.x - 100.0).abs() < 1e-6);
            assert!((start.y - 120.0).abs() < 1e-6);
            let end = traj.sample_at(traj.duration());
            assert!((end.x - 720.0).abs() < 1e-6);
            assert!((end.y - 480.0).abs() < 1e-6);
            assert_eq!(end.heading_rad, 0.0);
        }
    }

    #[test]
    fn idle_float_eases_to_exact_zero_at_click_impact() {
        let moving = idle_float_offset(1.0, 0.0);
        assert!(moving.dx_pt.abs() > 1.0);
        let at_click = idle_float_offset(1.0, 1.0);
        assert_eq!(at_click.dx_pt, 0.0);
        assert_eq!(at_click.dy_pt, 0.0);
        assert_eq!(at_click.tilt_rad, 0.0);
    }

    #[test]
    fn key_combo_chip_formatting_and_timing() {
        assert_eq!(
            format_key_combo_chip("c", &["cmd".to_string()]),
            "⌘C"
        );
        assert_eq!(
            format_key_combo_chip("return", &["shift".to_string()]),
            "⇧↩"
        );
        assert_eq!(key_combo_chip_alpha(50), 0.0);
        assert_eq!(key_combo_chip_alpha(250), 1.0);
        assert!(key_combo_chip_alpha(800) > 0.4 && key_combo_chip_alpha(800) < 0.6);
        assert_eq!(key_combo_chip_alpha(1050), 0.0);
    }
}
