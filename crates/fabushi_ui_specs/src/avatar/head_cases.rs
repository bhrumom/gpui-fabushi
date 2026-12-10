//! Pure-Rust 2.5D spherical head-turn projection and motion math for Fabushi's
//! 30 Head Cases Living Avatars (12 Buddhist Sutra figures + 18 Crew &《山海经》).
//!
//! Zero GPUI dependency and `#![forbid(unsafe_code)]`. Mirrors the exact spherical
//! coordinate projection, mood kinematics, blink/yawn rhythm, and click-power
//! envelopes from `fabushi_head_cases_v2.html`.

use std::f64::consts::PI;

use serde::{Deserialize, Serialize};

use crate::contracts::avatar::{AvatarMood, BloubExpression, PlushState};

use super::plush_motion::PlushFrameSample;

pub use super::head_cases_catalog::*;

pub const HEAD_CASE_POWER_DURATION_SEC: f64 = 2.8;
pub const HEAD_CASE_BLINK_DURATION_SEC: f64 = 0.18;
pub const HEAD_CASE_YAWN_DURATION_SEC: f64 = 2.1;
pub const HEAD_CASE_MAX_YAW_RAD: f64 = 1.18;
pub const HEAD_CASE_MAX_PITCH_RAD: f64 = 0.58;
pub const HEAD_CASE_MAX_ROLL_RAD: f64 = 0.42;

/// Projected 2.5D point on the elliptical head volume (`proj(lon, lat, rScale)`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HeadProjPoint {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub sx: f64,
}

/// Projects spherical `(lon, lat)` coordinates on a turned head ellipsoid (`rx`, `ry`, `head_cy`)
/// into 2D bust space with depth `z` and horizontal foreshortening `sx >= 0.06`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn project_head_point(
    lon: f64,
    lat: f64,
    r_scale: f64,
    yaw: f64,
    pitch: f64,
    rx: f64,
    ry: f64,
    head_cy: f64,
) -> HeadProjPoint {
    let a = lon + yaw * 0.95;
    let p = lat + pitch * 0.70;
    let cp = p.cos();
    HeadProjPoint {
        x: a.sin() * cp * rx * r_scale,
        y: head_cy + p.sin() * ry * r_scale,
        z: a.cos() * cp,
        sx: a.cos().max(0.06),
    }
}

#[inline]
pub fn head_case_clamp01(v: f64) -> f64 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
}

#[inline]
fn finite_clamp(v: f64, min: f64, max: f64) -> f64 {
    if v.is_finite() { v.clamp(min, max) } else { 0.0 }
}

/// Standard Hermite smoothstep matching `smoothstep(a, b, x)` in `fabushi_head_cases_v2.html`.
#[inline]
pub fn head_case_smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = head_case_clamp01((x - edge0) / (edge1 - edge0).max(1e-9));
    t * t * (3.0 - 2.0 * t)
}

/// Click-power envelope (`pEnv = smoothstep(0, 0.14, pT) * (1 - smoothstep(0.76, 1.0, pT))`).
#[inline]
pub fn head_case_power_envelope(power_t: f64) -> f64 {
    let pt = head_case_clamp01(power_t);
    if pt <= 0.0 || pt >= 1.0 {
        return 0.0;
    }
    head_case_smoothstep(0.0, 0.14, pt) * (1.0 - head_case_smoothstep(0.76, 1.0, pt))
}

/// Click-power envelope from elapsed seconds over `duration_sec` (default `2.8s`).
pub fn head_case_emote_envelope(elapsed_sec: f64, duration_sec: f64) -> f64 {
    if !elapsed_sec.is_finite() || !duration_sec.is_finite() || duration_sec <= 1e-6 {
        return 0.0;
    }
    if elapsed_sec <= 0.0 || elapsed_sec >= duration_sec {
        return 0.0;
    }
    head_case_power_envelope(elapsed_sec / duration_sec)
}

#[inline]
fn slot_hash_frac(slot: u64, salt: u64) -> f64 {
    let mut h = slot
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ salt.wrapping_add(1).wrapping_mul(0x517c_c1b7_2722_0a95);
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    ((h >> 40) as f64) / ((1_u64 << 24) as f64)
}

/// Deterministic autonomous blink curve (`0..=1`).
/// `Bodhidharma` blinks extra rarely (`~12s` slot for 面壁九年).
pub fn head_case_blink_amount(
    sec: f64,
    id: HeadCaseId,
    asleep: bool,
    reduced_motion: bool,
) -> f64 {
    if asleep {
        return 1.0;
    }
    if reduced_motion || !sec.is_finite() || sec <= 0.0 {
        return 0.0;
    }
    let idx = id.index();
    let slot_sec = if id == HeadCaseId::Bodhidharma { 12.0 } else { 4.4 };
    let shifted = sec + (idx as f64) * 0.67;
    let slot = (shifted / slot_sec).floor() as u64;
    let in_slot = shifted - (slot as f64) * slot_sec;
    let frac = slot_hash_frac(slot, idx as u64);
    let blink_start = if id == HeadCaseId::Bodhidharma {
        5.5 + frac * 4.5
    } else {
        1.2 + frac * 2.2
    };
    let dt = in_slot - blink_start;
    if dt >= 0.0 && dt <= HEAD_CASE_BLINK_DURATION_SEC {
        ((dt / HEAD_CASE_BLINK_DURATION_SEC) * PI).sin().clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Deterministic autonomous yawn envelope (`0..=1`, `2.1s` duration).
/// Sutra characters yawn more serenely/infrequently than Crew characters.
pub fn head_case_yawn_amount(sec: f64, id: HeadCaseId, suppressed: bool) -> f64 {
    if suppressed || !sec.is_finite() || sec <= 0.0 {
        return 0.0;
    }
    let idx = id.index();
    let slot_sec = if id.is_sutra() { 28.0 } else { 18.0 };
    let shifted = sec + (idx as f64) * 2.13;
    let slot = (shifted / slot_sec).floor() as u64;
    let in_slot = shifted - (slot as f64) * slot_sec;
    let frac = slot_hash_frac(slot.wrapping_add(0x41), (idx as u64).wrapping_add(97));
    let yawn_start = (slot_sec * 0.35) + frac * (slot_sec * 0.45);
    let dt = in_slot - yawn_start;
    if dt >= 0.0 && dt < HEAD_CASE_YAWN_DURATION_SEC {
        let u = dt / HEAD_CASE_YAWN_DURATION_SEC;
        (head_case_smoothstep(0.0, 0.25, u) * (1.0 - head_case_smoothstep(0.68, 1.0, u)))
            .clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Input parameters for evaluating one 2.5D Head Cases avatar frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeadCaseMotionInput {
    pub id: HeadCaseId,
    pub time_sec: f64,
    /// Click-power / emote intensity in `0.0..=1.0` (used directly when `power_t` is `None`).
    pub emote_k: f64,
    /// Optional explicit normalized click-power timeline `0.0..=1.0` (`elapsed / 2.8s`).
    pub power_t: Option<f64>,
    /// Normalized cursor look target in `[-1.0, 1.0] x [-1.0, 1.0]`.
    pub pointer_xy: Option<(f64, f64)>,
    /// Optional direct drag head-turn angles `(yaw_rad, pitch_rad)`.
    pub drag_yaw_pitch: Option<(f64, f64)>,
    pub mood: AvatarMood,
    pub thinking: bool,
    pub working: bool,
    pub waiting: bool,
    pub responded: bool,
    pub failed: bool,
    pub asleep: bool,
    pub reduced_motion: bool,
    pub is_hero: bool,
    pub seed_phase: f64,
}

impl HeadCaseMotionInput {
    /// Creates a calm idle motion input with deterministic phase for `id`.
    pub fn calm(id: HeadCaseId, time_sec: f64, is_hero: bool) -> Self {
        Self {
            id,
            time_sec,
            emote_k: 0.0,
            power_t: None,
            pointer_xy: None,
            drag_yaw_pitch: None,
            mood: AvatarMood::Idle,
            thinking: false,
            working: false,
            waiting: false,
            responded: false,
            failed: false,
            asleep: false,
            reduced_motion: false,
            is_hero,
            seed_phase: id.default_phase(),
        }
    }

    /// Applies an `AvatarMood` and synchronizes the matching explicit mood flags.
    pub const fn with_mood(mut self, mood: AvatarMood) -> Self {
        self.mood = mood;
        self.thinking = matches!(mood, AvatarMood::Connecting);
        self.working = matches!(mood, AvatarMood::Working);
        self.waiting = matches!(mood, AvatarMood::Waiting);
        self.responded = matches!(mood, AvatarMood::Responded);
        self.failed = matches!(mood, AvatarMood::Failed);
        self.asleep = matches!(mood, AvatarMood::Asleep);
        self
    }

    /// Sets click-power progress from elapsed seconds (`0.0..=HEAD_CASE_POWER_DURATION_SEC`).
    pub fn with_power_elapsed(mut self, elapsed_sec: f64) -> Self {
        if elapsed_sec.is_finite() && elapsed_sec > 0.0 && elapsed_sec < HEAD_CASE_POWER_DURATION_SEC
        {
            let pt = (elapsed_sec / HEAD_CASE_POWER_DURATION_SEC).clamp(0.0, 1.0);
            self.power_t = Some(pt);
            self.emote_k = head_case_power_envelope(pt);
        } else {
            self.power_t = None;
            self.emote_k = 0.0;
        }
        self
    }

    /// Maps an existing `PlushFrameSample` onto a `HeadCaseMotionInput` without breaking
    /// legacy `PlushFeltRenderer` contracts.
    pub fn from_plush_sample(sample: &PlushFrameSample) -> Self {
        Self::from_plush_sample_sized(sample, 64)
    }

    /// Maps an existing `PlushFrameSample` with an explicit pixel size (`is_hero = pixel_size >= 112`).
    pub fn from_plush_sample_sized(sample: &PlushFrameSample, pixel_size: u32) -> Self {
        let id = HeadCaseId::resolve(sample.character, sample.shape);
        let t = if sample.time_sec.is_finite() { sample.time_sec.max(0.0) } else { 0.0 };
        let asleep = sample.state == PlushState::Asleep;
        let thinking = sample.state == PlushState::Thinking;
        let waiting = sample.state == PlushState::Notify || sample.notif_ball.is_some();
        let failed = sample.state == PlushState::Failed;
        let responded =
            sample.state == PlushState::Idle && sample.expression == BloubExpression::Heureux;
        let working = !asleep && !failed && !thinking && !waiting
            && sample.state == PlushState::Idle && !sample.busy_dots.is_empty();
        let mood = if failed {
            AvatarMood::Failed
        } else if waiting {
            AvatarMood::Waiting
        } else if thinking {
            AvatarMood::Connecting
        } else if working {
            AvatarMood::Working
        } else if responded {
            AvatarMood::Responded
        } else if asleep {
            AvatarMood::Asleep
        } else {
            AvatarMood::Idle
        };
        let reduced_motion = t <= 1e-6
            || ((t - sample.state.frozen_pose_time()).abs() < 1e-9
                && (sample.breath_sy - 1.0).abs() < 1e-9
                && !thinking);
        let emote_k = match sample.state {
            PlushState::Wink | PlushState::Wide => 0.72,
            _ => 0.0,
        };
        let pointer_xy = if !asleep
            && !thinking
            && (sample.gaze.yaw.abs() > 1.5 || sample.gaze.pitch.abs() > 1.5)
        {
            Some((
                ((sample.gaze.yaw + 26.0) / 16.0).clamp(-1.0, 1.0),
                ((10.0 - sample.gaze.pitch) / 13.0).clamp(-1.0, 1.0),
            ))
        } else {
            None
        };
        Self {
            id, time_sec: t, emote_k, power_t: None, pointer_xy, drag_yaw_pitch: None,
            mood, thinking, working, waiting, responded, failed, asleep,
            reduced_motion, is_hero: pixel_size >= 112, seed_phase: id.default_phase(),
        }
    }
}

/// Complete deterministic 2.5D pose snapshot for rendering one Head Cases avatar frame.
///
/// `bob_y` and `jitter_x` are dimensionless head-radius (`R`) multiples; the renderer
/// scales them by pixel radius `R`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HeadCaseFramePose {
    pub id: HeadCaseId,
    pub time_sec: f64,
    pub phase: f64,
    pub yaw: f64,
    pub pitch: f64,
    pub roll: f64,
    pub bob_y: f64,
    pub jitter_x: f64,
    pub blink_amt: f64,
    pub yawn_amt: f64,
    pub happy_squint: bool,
    pub power_t: f64,
    pub power_env: f64,
    pub phantom_alpha: f64,
    pub asleep: bool,
    pub thinking: bool,
    pub working: bool,
    pub notify: bool,
    pub failed: bool,
    pub responded: bool,
}

impl HeadCaseFramePose {
    pub const fn spec(&self) -> HeadCaseSpec { self.id.spec() }

    #[inline]
    pub fn eyes_closed(&self) -> bool {
        self.blink_amt > 0.62 || self.asleep || self.yawn_amt > 0.35
    }

    #[inline]
    pub fn is_yawning(&self) -> bool { self.yawn_amt > 0.08 }

    #[inline]
    pub fn project(
        &self, lon: f64, lat: f64, r_scale: f64, rx: f64, ry: f64, head_cy: f64,
    ) -> HeadProjPoint {
        project_head_point(lon, lat, r_scale, self.yaw, self.pitch, rx, ry, head_cy)
    }
}

/// Evaluates the complete deterministic 2.5D Head Cases pose for one frame.
pub fn sample_head_case_pose(input: &HeadCaseMotionInput) -> HeadCaseFramePose {
    let sec = if input.reduced_motion || !input.time_sec.is_finite() {
        0.0
    } else {
        input.time_sec.max(0.0)
    };
    let phase = if input.seed_phase.is_finite() {
        input.seed_phase
    } else {
        input.id.default_phase()
    };
    let m = if input.reduced_motion { 0.0 } else { 1.0 };

    let asleep = input.asleep || input.mood == AvatarMood::Asleep;
    let failed = !asleep && (input.failed || input.mood == AvatarMood::Failed);
    let notify = !asleep && !failed && (input.waiting || input.mood == AvatarMood::Waiting);
    let thinking = !asleep && !failed && (input.thinking || input.mood == AvatarMood::Connecting);
    let working =
        !asleep && !failed && !thinking && (input.working || input.mood == AvatarMood::Working);
    let responded = !asleep && !failed && !thinking && !working
        && (input.responded || input.mood == AvatarMood::Responded);

    let (power_t, power_env) = if input.reduced_motion || asleep {
        (0.0, 0.0)
    } else if let Some(raw_pt) = input.power_t {
        let pt = head_case_clamp01(raw_pt);
        (pt, head_case_power_envelope(pt))
    } else {
        let ek = head_case_clamp01(input.emote_k);
        if ek <= 1e-6 { (0.0, 0.0) } else { ((ek * 0.65).clamp(0.0, 0.65), ek) }
    };

    let blink_amt = head_case_blink_amount(sec, input.id, asleep, input.reduced_motion);
    let yawn_suppressed =
        input.reduced_motion || asleep || failed || thinking || working || power_env > 0.05;
    let yawn_amt = head_case_yawn_amount(sec, input.id, yawn_suppressed);

    let (mut yaw, mut pitch, mut roll) = if let Some((dyaw, dpitch)) = input.drag_yaw_pitch {
        let y = finite_clamp(dyaw, -HEAD_CASE_MAX_YAW_RAD, HEAD_CASE_MAX_YAW_RAD);
        let p = finite_clamp(dpitch, -HEAD_CASE_MAX_PITCH_RAD, HEAD_CASE_MAX_PITCH_RAD);
        (y, p, y * 0.14)
    } else if let Some((px, py)) = input.pointer_xy {
        let nx = finite_clamp(px, -1.0, 1.0);
        let ny = finite_clamp(py, -1.0, 1.0);
        let y = (nx * 0.88).clamp(-0.88, 0.88);
        let p = (ny * 0.38).clamp(-0.38, 0.38);
        (y, p, y * 0.09)
    } else if input.reduced_motion || asleep {
        (0.0, 0.0, 0.0)
    } else {
        let glance_yaw = (sec * 0.34 + phase).sin() * 0.22 + (sec * 0.17 + phase * 1.7).cos() * 0.10;
        let glance_pitch =
            (sec * 0.27 + phase * 1.3).sin() * 0.08 + (sec * 0.13 + phase * 0.9).cos() * 0.04;
        (glance_yaw, glance_pitch, glance_yaw * 0.08)
    };

    let mut bob_y = (sec * 1.45 + phase).sin() * 0.032 * m;
    if yawn_amt > 0.05 {
        pitch -= yawn_amt * 0.16;
    }

    // Mood kinematics (1:1 with fabushi_head_cases_v2.html)
    if thinking {
        yaw += 0.42 + (sec * 1.5 + phase).sin() * 0.08 * m;
        pitch += -0.24 + (sec * 1.2).cos() * 0.04 * m;
        roll += 0.09;
    } else if working {
        yaw += if input.reduced_motion { 0.16 } else { (sec * 5.2 + phase).sin() * 0.26 };
        pitch += 0.12 + (sec * 9.0).sin() * 0.04 * m;
        bob_y += (sec * 8.0).sin() * 0.04 * m;
    } else if failed {
        yaw += if input.reduced_motion { -0.14 } else { (sec * 14.0).sin() * 0.18 };
        pitch += 0.18;
        roll += -0.10;
    } else if responded {
        bob_y += if input.reduced_motion { -0.05 } else { -(sec * 4.2).sin().abs() * 0.09 };
        roll += if input.reduced_motion { 0.05 } else { (sec * 4.2).sin() * 0.07 };
    } else if asleep {
        pitch += 0.30;
        roll += 0.16;
        bob_y += (sec * 1.4).sin() * 0.03 * m;
    } else if notify {
        pitch += -0.08;
        bob_y += -0.03 * (0.5 + 0.5 * (sec * 3.0 + phase).sin()) * m;
    }

    // Character-specific rhythm & power micro-jitter
    if input.id == HeadCaseId::Vinyl && !asleep {
        bob_y += (sec * 5.2 + phase).sin() * 0.035 * m;
        roll += (sec * 2.6 + phase).sin() * 0.04 * m;
    }
    if input.id == HeadCaseId::Budai && power_env > 0.1 {
        bob_y += (sec * 16.0).sin() * 0.06 * power_env * m;
    }

    let mut jitter_x = 0.0;
    if input.id == HeadCaseId::Aviator && power_env > 0.05 {
        jitter_x = (sec * 68.0).sin() * 0.09 * power_env * m;
    } else if matches!(input.id, HeadCaseId::Tiger | HeadCaseId::Weituo) && power_env > 0.05 {
        jitter_x = (sec * 54.0).sin() * 0.05 * power_env * m;
    }

    let phantom_alpha = if input.id == HeadCaseId::Phantom && power_env > 0.0 {
        let vanish = head_case_smoothstep(0.22, 0.36, power_t)
            * (1.0 - head_case_smoothstep(0.68, 0.84, power_t));
        (1.0 - vanish * 0.94).clamp(0.06, 1.0)
    } else {
        1.0
    };

    let happy_squint = !asleep
        && !failed
        && (responded
            || input.id == HeadCaseId::Budai
            || (input.id == HeadCaseId::Shakya && power_env > 0.2)
            || (input.id == HeadCaseId::Kasyapa && power_env > 0.2));

    HeadCaseFramePose {
        id: input.id, time_sec: sec, phase,
        yaw: yaw.clamp(-HEAD_CASE_MAX_YAW_RAD, HEAD_CASE_MAX_YAW_RAD),
        pitch: pitch.clamp(-HEAD_CASE_MAX_PITCH_RAD, HEAD_CASE_MAX_PITCH_RAD),
        roll: roll.clamp(-HEAD_CASE_MAX_ROLL_RAD, HEAD_CASE_MAX_ROLL_RAD),
        bob_y: bob_y.clamp(-0.35, 0.35),
        jitter_x: jitter_x.clamp(-0.15, 0.15),
        blink_amt, yawn_amt, happy_squint, power_t, power_env, phantom_alpha,
        asleep, thinking, working, notify, failed, responded,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use crate::avatar::plush_renderer::PlushFeltRenderer;
    use crate::avatar::plush_tint::PlushCharacterId;
    use crate::avatar::shanhaijing::ShanhaijingBeastId;
    use crate::contracts::avatar::{EngineShapeId, SEEDED_SUPPORTED_SILHOUETTES};

    use super::*;

    #[test]
    fn catalog_covers_all_30_characters_with_valid_metadata() {
        assert_eq!(HeadCaseId::ALL.len(), HEAD_CASE_COUNT);
        assert_eq!(HeadCaseId::SUTRA_ALL.len(), HEAD_CASE_SUTRA_COUNT);
        assert_eq!(HeadCaseId::CREW_ALL.len(), HEAD_CASE_CREW_COUNT);
        assert_eq!(HeadCaseId::ALL24.len(), HEAD_CASE_ALL24_COUNT);
        assert_eq!(HEAD_CASE_SPECS.len(), 30);

        let mut seen_ids = HashSet::new();
        let mut seen_wire = HashSet::new();
        let mut all24_count = 0usize;

        for (idx, id) in HeadCaseId::ALL.iter().copied().enumerate() {
            assert_eq!(id.index(), idx);
            let spec = id.spec();
            assert_eq!(spec.id, id);
            assert!(seen_ids.insert(id.as_str()));
            assert!(seen_wire.insert(spec.wire_id));
            assert!(!spec.display_en.is_empty() && !spec.display_zh.is_empty());
            assert!(!spec.role_zh.is_empty() && !spec.power_desc_zh.is_empty());
            assert!((0.75..=1.10).contains(&spec.head_w));
            assert!((0.85..=1.15).contains(&spec.head_h));
            if idx < HEAD_CASE_SUTRA_COUNT {
                assert_eq!(spec.group, HeadCaseGroup::Sutra);
                assert!(spec.wire_id.starts_with("sutra:") && id.is_sutra() && !id.is_crew());
            } else {
                assert_eq!(spec.group, HeadCaseGroup::Crew);
                assert!(spec.wire_id.starts_with("headcase:") && id.is_crew() && !id.is_sutra());
            }
            if spec.in_all24 {
                all24_count += 1;
            }
        }
        assert_eq!(all24_count, HEAD_CASE_ALL24_COUNT);
    }

    #[test]
    fn round_trip_parsing_and_wire_token_validation() {
        for id in HeadCaseId::ALL {
            assert_eq!(HeadCaseId::parse(id.as_str()), Some(id));
            assert_eq!(HeadCaseId::parse(id.wire_id()), Some(id));
            assert_eq!(
                HeadCaseId::parse(&format!("  {}  ", id.wire_id().to_ascii_uppercase())),
                Some(id)
            );
            assert_eq!(HeadCaseId::parse(&format!("headcase:{}", id.as_str())), Some(id));
            assert!(is_valid_head_case_wire_token(id.wire_id()));
            assert!(is_valid_head_case_wire_token(&format!("headcase:{}", id.as_str())));
        }

        for bad in ["", "   ", "sutra:astro", "sutra:../etc", "headcase:", "plush:", "plush:../etc"] {
            assert_eq!(HeadCaseId::parse(bad), None, "expected None for {bad:?}");
        }
        assert!(!is_valid_head_case_wire_token("sutra:astro"));
        assert!(!is_valid_head_case_wire_token("plush:nexo"));
        assert!(!is_valid_head_case_wire_token("shakya"));
    }

    #[test]
    fn legacy_plush_shanhaijing_and_seed_mappings_are_deterministic() {
        let legacy_slots = [
            ("plush:nexo", HeadCaseId::Ronin), ("plush:vita", HeadCaseId::Botanist),
            ("plush:cloe", HeadCaseId::Aviator), ("plush:malu", HeadCaseId::Kitsune),
            ("plush:yoshi", HeadCaseId::Noir), ("plush:fred", HeadCaseId::Astro),
            ("plush:squircle", HeadCaseId::Tiger), ("plush:nuage", HeadCaseId::Turtle),
            ("plush:fantome", HeadCaseId::Oracle), ("plush:poulpe", HeadCaseId::Shaman),
        ];
        let mut distinct = HashSet::new();
        for (wire, expected) in legacy_slots {
            assert_eq!(HeadCaseId::parse(wire), Some(expected));
            assert!(distinct.insert(expected));
        }
        assert_eq!(distinct.len(), 10);

        for beast in ShanhaijingBeastId::ALL {
            assert_eq!(HeadCaseId::parse(beast.preset_wire_id()), Some(HeadCaseId::from_shanhaijing(beast)));
        }
        for ch in PlushCharacterId::ALL {
            assert_eq!(
                HeadCaseId::from_shanhaijing(ShanhaijingBeastId::from_plush_character(ch)),
                HeadCaseId::from_plush_character(ch)
            );
        }

        let engine_targets: HashSet<_> = EngineShapeId::ALL.iter().copied().map(HeadCaseId::from_engine_shape).collect();
        assert_eq!(engine_targets.len(), EngineShapeId::ALL.len());
        let seeded_targets: HashSet<_> = SEEDED_SUPPORTED_SILHOUETTES.iter().copied().map(HeadCaseId::from_bloub_shape).collect();
        assert_eq!(seeded_targets.len(), SEEDED_SUPPORTED_SILHOUETTES.len());

        assert_eq!(HeadCaseId::from_seed("sutra:shakya"), HeadCaseId::Shakya);
        assert_eq!(HeadCaseId::from_seed("plush:nexo"), HeadCaseId::Ronin);
        assert_eq!(HeadCaseId::from_seed("research_bot_42"), HeadCaseId::from_seed("research_bot_42"));
        let _ = HeadCaseId::from_seed("");

        let mut renderer = PlushFeltRenderer::for_character(PlushCharacterId::Nexo, PlushState::Thinking);
        let sample = renderer.sample_plush_frame(1.4, false);
        let motion = HeadCaseMotionInput::from_plush_sample(&sample);
        assert_eq!(motion.id, HeadCaseId::Ronin);
        assert!(motion.thinking);
    }

    #[test]
    fn poses_stay_bounded_across_all_30_characters_and_moods() {
        for id in HeadCaseId::ALL {
            for mood in AvatarMood::ALL {
                let mut input = HeadCaseMotionInput::calm(id, 1.85, true).with_mood(mood);
                input.emote_k = 0.7;
                let pose = sample_head_case_pose(&input);
                assert_eq!(pose.id, id);
                assert!((-HEAD_CASE_MAX_YAW_RAD..=HEAD_CASE_MAX_YAW_RAD).contains(&pose.yaw));
                assert!((-HEAD_CASE_MAX_PITCH_RAD..=HEAD_CASE_MAX_PITCH_RAD).contains(&pose.pitch));
                assert!((-HEAD_CASE_MAX_ROLL_RAD..=HEAD_CASE_MAX_ROLL_RAD).contains(&pose.roll));
                assert!((-0.35..=0.35).contains(&pose.bob_y));
                assert!((-0.15..=0.15).contains(&pose.jitter_x));
                assert!((0.0..=1.0).contains(&pose.blink_amt));
                assert!((0.0..=1.0).contains(&pose.yawn_amt));
                assert!((0.0..=1.0).contains(&pose.power_t) && (0.0..=1.0).contains(&pose.power_env));
                assert!((0.06..=1.0).contains(&pose.phantom_alpha));
                if mood == AvatarMood::Asleep {
                    assert!((pose.blink_amt - 1.0).abs() < 1e-9);
                    assert_eq!(pose.power_env, 0.0);
                    assert!(pose.eyes_closed());
                }
            }
        }

        let phantom_mid = sample_head_case_pose(
            &HeadCaseMotionInput::calm(HeadCaseId::Phantom, 1.2, true).with_power_elapsed(1.4),
        );
        assert!(phantom_mid.phantom_alpha < 0.10 && phantom_mid.power_env > 0.95);

        let mut nan_input = HeadCaseMotionInput::calm(HeadCaseId::Budai, f64::NAN, false);
        nan_input.pointer_xy = Some((f64::INFINITY, f64::NEG_INFINITY));
        nan_input.reduced_motion = true;
        let clean = sample_head_case_pose(&nan_input);
        assert!(clean.yaw.is_finite() && clean.pitch.is_finite() && clean.bob_y.is_finite());
        assert!(clean.happy_squint && clean.power_env == 0.0);

        let mut left_in = HeadCaseMotionInput::calm(HeadCaseId::Shakya, 0.5, true);
        left_in.pointer_xy = Some((-0.9, -0.3));
        let mut right_in = HeadCaseMotionInput::calm(HeadCaseId::Shakya, 0.5, true);
        right_in.pointer_xy = Some((0.9, -0.3));
        let left_pose = sample_head_case_pose(&left_in);
        let right_pose = sample_head_case_pose(&right_in);
        assert!(left_pose.yaw < -0.7 && right_pose.yaw > 0.7);
        assert!((left_pose.yaw + right_pose.yaw).abs() < 1e-9);
    }

    #[test]
    fn three_quarter_profile_nose_protrusion_geometry() {
        let (rx, ry, head_cy) = (34.0, 42.0, -11.0);

        let front = project_head_point(0.0, 0.14, 1.24, 0.0, 0.0, rx, ry, head_cy);
        assert!(front.x.abs() < 1e-9 && (front.sx - 1.0).abs() < 1e-9 && front.z > 0.98);

        let bridge = project_head_point(0.0, -0.04, 1.02, 0.85, 0.0, rx, ry, head_cy);
        let tip = project_head_point(0.0, 0.14, 1.24, 0.85, 0.0, rx, ry, head_cy);
        assert!(tip.x > bridge.x + 4.0 && tip.y > bridge.y && (0.06..=1.0).contains(&tip.sx));

        let steep_right = project_head_point(0.0, 0.14, 1.24, 1.05, 0.0, rx, ry, head_cy);
        let steep_left = project_head_point(0.0, 0.14, 1.24, -1.05, 0.0, rx, ry, head_cy);
        assert!(steep_right.x > rx && steep_left.x < -rx);
        assert!((steep_right.x + steep_left.x).abs() < 1e-9);

        let mut resp = PlushFeltRenderer::new(
            EngineShapeId::Cercle, "#e8483f", BloubExpression::Heureux, PlushState::Idle,
        );
        let resp_motion = HeadCaseMotionInput::from_plush_sample(&resp.sample_plush_frame(1.0, false));
        assert_eq!(resp_motion.id, HeadCaseId::Shakya);
        assert!(resp_motion.responded && resp_motion.mood == AvatarMood::Responded);
    }
}
