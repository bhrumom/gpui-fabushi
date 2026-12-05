//! Pure-Rust 2D parametric avatar poses, Mulberry32 PRNG, liveliness & orbital arcs.

use std::f64::consts::{PI, TAU};
use std::sync::LazyLock;

use openbot_contracts::{BloubExpression, BloubParametricState, EngineShapeId};
use serde::{Deserialize, Serialize};

use super::eyefit_data::{
    ComposedEyeTransform, EyeSpec, GazeAngles, EYE_H_DEFAULT, EYE_SPLIT_DEFAULT, EYE_W_DEFAULT,
    REST_GAZE,
};
use super::silhouettes::{fmt_svg_num, Silhouette};

/// Shape & expression morph duration in seconds (`0.45`).
pub const SHAPE_MORPH_SEC: f64 = 0.45;
/// Pointer look damping duration in seconds (`LOOK_MORPH = 0.24`).
pub const LOOK_MORPH_SEC: f64 = 0.24;
/// Pointer turn-in duration in seconds (`TURN_TIME = 1.1`).
pub const TURN_TIME_SEC: f64 = 1.1;
/// Standalone spin-in tour duration in seconds (`TOUR_TIME = 1.5`).
pub const TOUR_TIME_SEC: f64 = 1.5;
/// Scheduled blink duration in seconds (`be = 0.18`).
pub const BLINK_DURATION_SEC: f64 = 0.18;
/// State entry blink duration in seconds (`At = 0.20`).
pub const BLINK_IN_DURATION_SEC: f64 = 0.20;
/// Breathing period in seconds (`3.4`).
pub const BREATH_PERIOD_SEC: f64 = 3.4;
/// Breathing vertical scale amplitude (`0.005`).
pub const BREATH_AMPLITUDE: f64 = 0.005;
/// Sub-pixel jitter threshold in device pixels (`1 / 32 = 0.03125`).
pub const SUBPIXEL_FRACTION: f64 = 1.0 / 32.0;

/// Active avatar cadence (`80` FPS).
pub const AVATAR_FPS_ACTIVE: u32 = 80;
/// Background avatar cadence (`30` FPS).
pub const AVATAR_FPS_BACKGROUND: u32 = 30;
/// Mobile orbit cache FPS (`30`).
pub const ORBIT_FPS: u32 = 30;
/// Mobile orbit cycle duration (`3.6`s).
pub const ORBIT_CYCLE_SEC: f64 = 3.6;
/// Mobile orbit phase offset (`1.2`s).
pub const ORBIT_START_SEC: f64 = 1.2;
/// Mobile orbit prebaked frame count (`108`).
pub const ORBIT_FRAME_TOTAL: usize = 108;

/// Exact unsigned `u32` Mulberry32 PRNG matching JS `Math.imul` + `>>>` bit-for-bit (`ee`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mulberry32(u32);

impl Mulberry32 {
    #[inline]
    pub const fn new(seed: u32) -> Self {
        Self(seed)
    }

    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(1_831_565_813);
        let mut e = (self.0 ^ (self.0 >> 15)).wrapping_mul(1 | self.0);
        e = e.wrapping_add((e ^ (e >> 7)).wrapping_mul(61 | e)) ^ e;
        f64::from(e ^ (e >> 14)) / 4_294_967_296.0
    }
}

/// Pointer input device classification (`event.pointerType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PointerKind {
    Mouse,
    Pen,
    Touch,
}

/// Head/gaze override target (`Look` in `@norbert_bodziony/bloub`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LookOverride {
    pub yaw: f64,
    pub pitch: f64,
    pub mix: f64,
    pub spin: f64,
    pub wander: f64,
    pub blink: Option<f64>,
}

impl LookOverride {
    pub const REST: Self = Self {
        yaw: 0.0,
        pitch: 0.0,
        mix: 0.0,
        spin: 0.0,
        wander: 1.0,
        blink: None,
    };

    pub const PLUSH_REST: Self = Self {
        yaw: 0.0,
        pitch: 0.0,
        mix: 0.0,
        spin: 0.0,
        wander: 0.4,
        blink: None,
    };

    pub const PLUSH_THINK: Self = Self {
        yaw: 18.0,
        pitch: 22.0,
        mix: 1.0,
        spin: 0.0,
        wander: 0.4,
        blink: None,
    };

    pub const PLUSH_ASLEEP: Self = Self {
        yaw: 0.0,
        pitch: 0.0,
        mix: 0.0,
        spin: 0.0,
        wander: 0.15,
        blink: Some(0.0),
    };
}

impl Default for LookOverride {
    fn default() -> Self {
        Self::REST
    }
}

/// Parametric seed for a 3D depth-split orbital ring/swoosh/ribbon (`ne`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrbitalArcSeed {
    pub a: f64,
    pub k: f64,
    pub tilt: f64,
    pub speed: f64,
    pub phase: f64,
    pub sweep: f64,
    pub hue: f64,
    pub hue_span: f64,
    pub width: f64,
    pub cx: f64,
    pub cy: f64,
}

/// Linear gradient specification in viewBox coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct ArcGradient {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub stops: [String; 3],
}

/// Depth-split orbital arc sample (`front` & `back` SVG paths + viewBox polylines).
#[derive(Debug, Clone, PartialEq)]
pub struct OrbitalArcSample {
    pub id: String,
    pub front: String,
    pub back: String,
    pub front_polylines: Vec<Vec<(f64, f64)>>,
    pub back_polylines: Vec<Vec<(f64, f64)>>,
    pub width: f64,
    pub opacity: f64,
    pub gradient: ArcGradient,
}

/// Particle / dot ornament sample in viewBox coordinates (`[-158, 158]`).
#[derive(Debug, Clone, PartialEq)]
pub struct DotSample {
    pub x: f64,
    pub y: f64,
    pub r: f64,
    pub opacity: f64,
    pub depth: Option<f64>,
    pub d: Option<String>,
    pub rot_deg: f64,
}

/// Notification badge & rim notch sample in viewBox coordinates (`[-158, 158]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NotifSample {
    pub x: f64,
    pub y: f64,
    pub r: f64,
    pub notch: f64,
}

/// Organic wander, float drift, breathing scale, and blink lid sample (`xe`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LivelinessSample {
    pub d_yaw: f64,
    pub d_pitch: f64,
    pub d_roll: f64,
    pub drift_x: f64,
    pub drift_y: f64,
    pub breath_sy: f64,
    pub lid: f64,
}

/// Complete sampled frame from `BloubBotEngine` (`SCOPE.md §3.1`).
#[derive(Debug, Clone, PartialEq)]
pub struct BloubFrameSample {
    pub shape: EngineShapeId,
    pub state: BloubParametricState,
    pub expression: BloubExpression,
    pub time_sec: f64,
    pub silhouette: Silhouette,
    pub body_path: String,
    pub breath_sy: f64,
    pub wander_active: bool,
    pub gaze: GazeAngles,
    pub split: f64,
    pub eyes: [ComposedEyeTransform; 2],
    pub zero_clipping: bool,
    pub body_alpha: f64,
    pub eye_alpha: f64,
    pub dots: Vec<DotSample>,
    pub arcs: Vec<OrbitalArcSample>,
    pub notif: Option<NotifSample>,
    pub dots_behind: bool,
}

#[inline]
pub(crate) fn ease_out_cubic(u: f64) -> f64 {
    let inv = 1.0 - u.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

#[inline]
pub(crate) fn ease_in_out_cubic(u: f64) -> f64 {
    let t = u.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        let k = -2.0 * t + 2.0;
        1.0 - (k * k * k) * 0.5
    }
}

#[inline]
pub(crate) fn ease_out_quint(u: f64) -> f64 {
    let inv = 1.0 - u.clamp(0.0, 1.0);
    let inv2 = inv * inv;
    1.0 - inv2 * inv2 * inv
}

pub(crate) static BLINK_SCHEDULE: LazyLock<Vec<f64>> = LazyLock::new(|| {
    let mut rng = Mulberry32::new(24301);
    let mut schedule = Vec::with_capacity(320);
    let mut t = 1.4;
    while t < 900.0 {
        schedule.push(t);
        t += 1.9 + rng.next_f64() * 2.7;
        if rng.next_f64() < 0.18 {
            schedule.push(t);
            t += 0.24;
        }
    }
    schedule
});

/// Deterministic 317-entry Mulberry32(`24301`) blink schedule over `0..900` seconds (`P`).
#[inline]
pub fn blink_schedule() -> &'static [f64] {
    BLINK_SCHEDULE.as_slice()
}

/// Evaluates scheduled eyelid openness at `t` seconds (`F(t)` in `0.0..=1.0`, `be = 0.18`s).
pub fn blink_lid_at(t: f64) -> f64 {
    if !t.is_finite() || t < 0.0 {
        return 1.0;
    }
    let query_t = if t >= 900.0 { t % 900.0 } else { t };
    for &n in blink_schedule() {
        if query_t < n {
            break;
        }
        let r = (query_t - n) / BLINK_DURATION_SEC;
        if (0.0..=1.0).contains(&r) {
            return if r < 0.45 {
                1.0 - r / 0.45
            } else {
                (r - 0.45) / 0.55
            };
        }
    }
    1.0
}

/// Thinking-dot staggered cosine pulse (`st(e, idx)`).
#[inline]
pub fn dot_pulse(e: f64, idx: usize) -> f64 {
    let n = ((((e - (idx as f64) * 0.5) / 1.5) % 1.0) + 1.0) % 1.0;
    let wave = if n < 0.5 {
        0.5 - 0.5 * (n * TAU).cos()
    } else {
        0.0
    };
    (wave * 2.0).clamp(0.0, 1.0)
}

/// 3-harmonic organic oscillator (`w(t, period, phase)`).
#[inline]
pub fn harmonic_wave(t: f64, period: f64, phase: f64) -> f64 {
    let r = (TAU * t) / period;
    0.55 * (r + phase).sin()
        + 0.30 * (2.0 * r + 1.7 * phase + 1.1).sin()
        + 0.15 * (3.0 * r + 2.3 * phase + 2.4).sin()
}

/// Samples organic gaze wander, float drift, `3.4`s breathing `sy`, and blink lid (`xe`).
pub fn liveliness_at(t: f64, wander: f64, blink: bool, float_enabled: bool) -> LivelinessSample {
    let d_yaw = (harmonic_wave(t, 11.3, 0.4) * 5.5 + harmonic_wave(t, 3.7, 2.1) * 1.6) * wander;
    let d_pitch = (harmonic_wave(t, 9.1, 1.3) * 4.2 + harmonic_wave(t, 4.3, 0.7) * 1.3) * wander;
    let d_roll = harmonic_wave(t, 13.7, 3.2) * 2.2 * wander;
    let drift_x = if float_enabled {
        harmonic_wave(t, 7.9, 1.9) * 0.006
    } else {
        0.0
    };
    let drift_y = if float_enabled {
        harmonic_wave(t, 5.3, 0.3) * 0.007
    } else {
        0.0
    };
    let breath_sy = if float_enabled {
        1.0 + ((t / BREATH_PERIOD_SEC) * TAU).sin() * BREATH_AMPLITUDE
    } else {
        1.0
    };
    let lid = if blink { blink_lid_at(t) } else { 1.0 };
    LivelinessSample {
        d_yaw,
        d_pitch,
        d_roll,
        drift_x,
        drift_y,
        breath_sy,
        lid,
    }
}

/// Converts HSL (`hue` degrees, `s`, `l` in `0..=1`) to `#rrggbb` (`te`).
pub fn hsl_to_hex(hue: f64, s: f64, l: f64) -> String {
    let h = ((hue % 360.0) + 360.0) % 360.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
    let m = l - c * 0.5;
    let (r1, g1, b1) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let to_u8 = |v: f64| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", to_u8(r1), to_u8(g1), to_u8(b1))
}

/// Samples a 3D depth-split orbital arc (`ne(seed, t, scale, id, opacity)`).
pub fn sample_orbital_arc(
    seed: &OrbitalArcSeed,
    t: f64,
    scale: f64,
    id: String,
    opacity: f64,
) -> OrbitalArcSample {
    let a0 = seed.phase + t * seed.speed * TAU;
    let (si, co) = seed.tilt.sin_cos();
    let cz = (1.0 - seed.k * seed.k).max(0.0).sqrt();
    let span = seed.sweep * TAU;

    let mut front = String::new();
    let mut back = String::new();
    let mut front_polylines: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut back_polylines: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut prev_behind: Option<bool> = None;

    for step in 0..=64 {
        let ang = a0 + ((step as f64) / 64.0) * span;
        let (sa, ca) = ang.sin_cos();
        let mx = (seed.a * (ca * co + sa * -si * seed.k) + seed.cx) * scale;
        let my = (seed.a * (ca * si + sa * co * seed.k) + seed.cy) * scale;
        let behind = (seed.a * sa * cz) < 0.0;
        let cont = prev_behind == Some(behind);
        let cmd = if cont { 'L' } else { 'M' };

        if behind {
            back.push(cmd);
            back.push_str(&fmt_svg_num(mx));
            back.push(' ');
            back.push_str(&fmt_svg_num(my));
            if cont {
                if let Some(last) = back_polylines.last_mut() {
                    last.push((mx, my));
                }
            } else {
                back_polylines.push(vec![(mx, my)]);
            }
        } else {
            front.push(cmd);
            front.push_str(&fmt_svg_num(mx));
            front.push(' ');
            front.push_str(&fmt_svg_num(my));
            if cont {
                if let Some(last) = front_polylines.last_mut() {
                    last.push((mx, my));
                }
            } else {
                front_polylines.push(vec![(mx, my)]);
            }
        }
        prev_behind = Some(behind);
    }

    let dx = co * seed.a * scale;
    let dy = si * seed.a * scale;
    let cx = seed.cx * scale;
    let cy = seed.cy * scale;
    let gradient = ArcGradient {
        x1: super::silhouettes::js_round2(cx - dx),
        y1: super::silhouettes::js_round2(cy - dy),
        x2: super::silhouettes::js_round2(cx + dx),
        y2: super::silhouettes::js_round2(cy + dy),
        stops: [
            hsl_to_hex(seed.hue, 0.55, 0.62),
            hsl_to_hex(seed.hue + 0.5 * seed.hue_span, 0.55, 0.62),
            hsl_to_hex(seed.hue + seed.hue_span, 0.55, 0.62),
        ],
    };

    OrbitalArcSample {
        id,
        front,
        back,
        front_polylines,
        back_polylines,
        width: seed.width * scale,
        opacity: opacity.clamp(0.0, 1.0),
        gradient,
    }
}

/// Seed for a `burst` state particle (`oe`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BurstParticleSeed {
    pub birth: f64,
    pub angle: f64,
    pub rho: f64,
}

/// 6 Mulberry32(`659918`) orbital rings (`re`).
pub static RINGS: LazyLock<[OrbitalArcSeed; 6]> = LazyLock::new(|| {
    let mut rng = Mulberry32::new(659_918);
    std::array::from_fn(|i| {
        let idx = i as f64;
        OrbitalArcSeed {
            a: 1.3 + rng.next_f64() * 0.1,
            k: 0.05 + rng.next_f64() * 0.4,
            tilt: (idx / 6.0) * PI + rng.next_f64() * 0.5,
            speed: 3.0 + rng.next_f64() * 0.7,
            phase: rng.next_f64() * TAU,
            sweep: 0.6 + rng.next_f64() * 0.25,
            hue: idx * 60.0 + rng.next_f64() * 30.0,
            hue_span: 60.0 + rng.next_f64() * 60.0,
            width: 0.05 + rng.next_f64() * 0.012,
            cx: 0.0,
            cy: 0.1,
        }
    })
});

/// 4 deterministic `play` state swoosh arcs (`D`).
pub static SWOOSH: LazyLock<[OrbitalArcSeed; 4]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let idx = i as f64;
        OrbitalArcSeed {
            a: 0.78 + idx * 0.2,
            k: 0.05 + idx * 0.02,
            tilt: -0.62 + idx * 0.05,
            speed: 0.3,
            phase: 0.06 * idx,
            sweep: 0.4,
            hue: 95.0 + idx * 62.0,
            hue_span: 100.0,
            width: 0.05,
            cx: 0.0,
            cy: -0.12,
        }
    })
});

/// 5 Mulberry32(`48879`) burst particle seeds (`oe`).
pub static BURST: LazyLock<[BurstParticleSeed; 5]> = LazyLock::new(|| {
    let mut rng = Mulberry32::new(48_879);
    std::array::from_fn(|i| BurstParticleSeed {
        birth: (i as f64) * 0.2,
        angle: rng.next_f64() * TAU,
        rho: 0.58 + rng.next_f64() * 0.18,
    })
});

/// 4 Mulberry32(`49383`) comet ribbon seeds (`le`).
pub static COMET_RIBBONS: LazyLock<[OrbitalArcSeed; 4]> = LazyLock::new(|| {
    let mut rng = Mulberry32::new(49_383);
    std::array::from_fn(|i| {
        let idx = i as f64;
        let n = idx - 1.5;
        OrbitalArcSeed {
            a: 0.85 * (1.0 + n * 0.03),
            k: (0.15 / 0.85) * (1.0 + n * 0.16),
            tilt: (34.0 * PI) / 180.0 + n * 0.035,
            speed: 210.0 / 360.0,
            phase: -idx * 0.045 + rng.next_f64() * 0.012,
            sweep: 0.34,
            hue: idx * 85.0 + rng.next_f64() * 20.0,
            hue_span: 80.0,
            width: 0.095,
            cx: 0.0,
            cy: 0.0,
        }
    })
});

/// Mobile orbit frame index (`bloub-orbit.ts:L59-L62`).
#[inline]
pub fn orbit_frame_index(clock_sec: f64, count: usize) -> usize {
    if count == 0 || !clock_sec.is_finite() {
        return 0;
    }
    let wrapped =
        (((clock_sec + ORBIT_START_SEC) % ORBIT_CYCLE_SEC) + ORBIT_CYCLE_SEC) % ORBIT_CYCLE_SEC;
    ((wrapped * (ORBIT_FPS as f64)).floor() as usize) % count
}

/// Standalone `1.5`s spin-in tour look (`tourLook(t)`).
pub fn tour_look(t_sec: f64) -> LookOverride {
    let u = ease_in_out_cubic((t_sec / TOUR_TIME_SEC).clamp(0.0, 1.0));
    LookOverride {
        yaw: 0.0,
        pitch: 0.0,
        mix: 0.0,
        spin: 360.0 * (1.0 - u),
        wander: 1.0,
        blink: None,
    }
}

#[derive(Debug, Clone, Copy)]
pub struct StateMeta {
    pub dur: f64,
    pub min_dur: f64,
    pub morph: f64,
    pub blink_in: bool,
    pub base_face: bool,
    pub base_body: bool,
}

/// Returns timing and composition metadata (`STATE_BY_ID`) for any of the 15 parametric states.
pub const fn state_meta(state: BloubParametricState) -> StateMeta {
    match state {
        BloubParametricState::Idle => StateMeta {
            dur: 2.4,
            min_dur: 0.6,
            morph: 0.45,
            blink_in: false,
            base_face: true,
            base_body: true,
        },
        BloubParametricState::Thinking => StateMeta {
            dur: 2.6,
            min_dur: 0.6,
            morph: 0.4,
            blink_in: true,
            base_face: false,
            base_body: false,
        },
        BloubParametricState::Wink => StateMeta {
            dur: 1.6,
            min_dur: 0.6,
            morph: 0.3,
            blink_in: true,
            base_face: false,
            base_body: true,
        },
        BloubParametricState::Wide => StateMeta {
            dur: 1.8,
            min_dur: 0.6,
            morph: 0.55,
            blink_in: true,
            base_face: false,
            base_body: true,
        },
        BloubParametricState::Alert => StateMeta {
            dur: 2.4,
            min_dur: 2.0,
            morph: 0.45,
            blink_in: false,
            base_face: false,
            base_body: false,
        },
        BloubParametricState::Notify => StateMeta {
            dur: 2.2,
            min_dur: 0.6,
            morph: 0.5,
            blink_in: true,
            base_face: false,
            base_body: true,
        },
        BloubParametricState::Exclaim => StateMeta {
            dur: 2.0,
            min_dur: 0.6,
            morph: 0.45,
            blink_in: false,
            base_face: false,
            base_body: false,
        },
        BloubParametricState::Sleep => StateMeta {
            dur: 2.4,
            min_dur: 0.6,
            morph: 0.5,
            blink_in: false,
            base_face: false,
            base_body: false,
        },
        BloubParametricState::Egg => StateMeta {
            dur: 1.8,
            min_dur: 0.6,
            morph: 0.4,
            blink_in: true,
            base_face: false,
            base_body: false,
        },
        BloubParametricState::Hexagon => StateMeta {
            dur: 1.6,
            min_dur: 0.6,
            morph: 0.4,
            blink_in: true,
            base_face: false,
            base_body: false,
        },
        BloubParametricState::Play => StateMeta {
            dur: 2.0,
            min_dur: 0.6,
            morph: 0.5,
            blink_in: true,
            base_face: false,
            base_body: false,
        },
        BloubParametricState::Orbit => StateMeta {
            dur: 3.4,
            min_dur: 2.5,
            morph: 0.6,
            blink_in: false,
            base_face: false,
            base_body: false,
        },
        BloubParametricState::Swirl => StateMeta {
            dur: 1.3,
            min_dur: 1.3,
            morph: 0.3,
            blink_in: true,
            base_face: true,
            base_body: true,
        },
        BloubParametricState::Burst => StateMeta {
            dur: 2.6,
            min_dur: 2.4,
            morph: 0.4,
            blink_in: false,
            base_face: false,
            base_body: false,
        },
        BloubParametricState::Comet => StateMeta {
            dur: 2.4,
            min_dur: 2.4,
            morph: 0.45,
            blink_in: false,
            base_face: false,
            base_body: false,
        },
    }
}

#[inline]
pub const fn state_pose_duration(state: BloubParametricState) -> f64 {
    state_meta(state).dur
}

#[inline]
pub const fn state_morph_duration(state: BloubParametricState) -> f64 {
    state_meta(state).morph
}

#[derive(Debug, Clone)]
pub(crate) struct RawArcSpec {
    pub(crate) id: String,
    pub(crate) seed: OrbitalArcSeed,
    pub(crate) t: f64,
    pub(crate) opacity: f64,
}

#[derive(Debug, Clone)]
pub(crate) struct RawPose {
    pub(crate) sil: Silhouette,
    pub(crate) off_x: f64,
    pub(crate) off_y: f64,
    pub(crate) gaze: GazeAngles,
    pub(crate) split: f64,
    pub(crate) eyes: [EyeSpec; 2],
    pub(crate) eye_alpha: f64,
    pub(crate) body_alpha: f64,
    pub(crate) dots: Vec<DotSample>,
    pub(crate) arcs: Vec<RawArcSpec>,
    pub(crate) notif: Option<NotifSample>,
    pub(crate) dots_behind: bool,
}

impl Default for RawPose {
    fn default() -> Self {
        Self {
            sil: Silhouette::circle(1.0),
            off_x: 0.0,
            off_y: 0.0,
            gaze: REST_GAZE,
            split: EYE_SPLIT_DEFAULT,
            eyes: [
                EyeSpec::new(EYE_W_DEFAULT, EYE_H_DEFAULT, 0.0, 1.0),
                EyeSpec::new(EYE_W_DEFAULT, EYE_H_DEFAULT, 0.0, 1.0),
            ],
            eye_alpha: 1.0,
            body_alpha: 1.0,
            dots: Vec::new(),
            arcs: Vec::new(),
            notif: None,
            dots_behind: false,
        }
    }
}

pub(crate) fn sym_open_eyes(w: f64, h: f64) -> [EyeSpec; 2] {
    [EyeSpec::new(w, h, 0.0, 1.0), EyeSpec::new(w, h, 0.0, 1.0)]
}

pub(crate) fn sample_burst_dots(e: f64) -> Vec<DotSample> {
    let mut out = Vec::new();
    for seed in BURST.iter() {
        let age = e - seed.birth;
        if !(0.0..=0.62).contains(&age) {
            continue;
        }
        let rad = seed.rho * 0.75_f64.powf(age * 10.0);
        let ang = seed.angle + age * ((100.0 * PI) / 180.0);
        let opacity = (age / 0.06).clamp(0.0, 1.0) * ((0.62 - age) / 0.08).clamp(0.0, 1.0);
        out.push(DotSample {
            x: ang.cos() * rad,
            y: ang.sin() * rad,
            r: 0.04 + 0.028 * (age / 0.55).clamp(0.0, 1.0),
            opacity,
            depth: Some((1.0 - rad / 0.8).clamp(0.0, 1.0)),
            d: None,
            rot_deg: 0.0,
        });
    }
    out
}


