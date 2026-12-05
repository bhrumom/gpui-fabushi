//! Pure-Rust plush motion tracks, gaze look presets, transitions, and frame sample structs.

use std::f64::consts::{PI, TAU};

use crate::contracts::avatar::{
    BloubExpression, BloubParametricState, EngineShapeId, PlushState, PlushTransition,
};
use serde::{Deserialize, Serialize};

use super::bot_engine_pose::{SHAPE_MORPH_SEC, dot_pulse};
use super::eyefit_data::{
    ComposedEyeTransform, ExpressionDef, EyeSpec, GazeAngles, expression_def,
};
use super::plush_tint::*;
use super::silhouettes::{RAYON, Silhouette, engine_shape_radii};

const POP_SHRINK_SEC: f64 = 0.225;
const POP_GROW_SEC: f64 = 0.45;
const EMERGE_SEC: f64 = 0.30;
const SHAKE_SEC: f64 = 0.80;
const SHAKE_YAW_DEG: f64 = 12.0;

pub fn lid_mask(
    matrix: &[f64; 6],
    open: f64,
    rest: f64,
    capsule_half: (f64, f64),
    image_extent: (f64, f64),
) -> Option<PlushLidMask> {
    if open >= rest || (rest - BLINK_CLOSED) <= 1e-9 {
        return None;
    }
    let s = clamp01((open - BLINK_CLOSED) / (rest - BLINK_CLOSED));
    let short = capsule_half.0.min(capsule_half.1);
    let fringe = LID_FRINGE * 2.0 * short;
    let full = fringe.max(
        (image_extent.0 - capsule_half.0 + short).hypot(image_extent.1 - capsule_half.1 + short)
            - short,
    );
    let margin = fringe + s.powi(8) * (full - fringe);
    let soft = LID_SOFT * 2.0 * short;
    let make_band = |band: usize| {
        let grow = margin + soft * (band as f64) / (LID_BANDS as f64);
        LidBand {
            w: capsule_half.0 + grow,
            h: capsule_half.1 + grow,
            r: short + grow,
            alpha: 1.0 / ((band + 1) as f64),
        }
    };
    Some(PlushLidMask {
        cx: matrix[4],
        cy: matrix[5],
        s,
        bands: [make_band(3), make_band(2), make_band(1), make_band(0)],
    })
}

/// Adaptive optical eye scale for small avatar sizes (`1.30 -> 1.0` across `18px..=36px`).
pub fn small_size_eye_scale(size_px: f32) -> f64 {
    if !size_px.is_finite() || size_px >= 36.0 {
        return 1.0;
    }
    if size_px <= 18.0 {
        return SMALL_AVATAR_EYE_SCALE_MAX;
    }
    let t = f64::from((size_px - 18.0) / (36.0 - 18.0)).clamp(0.0, 1.0);
    lerp(SMALL_AVATAR_EYE_SCALE_MAX, 1.0, t)
}

/// Optical-rim anchoring offsets when enlarging plush eyes (`rt`, `plush.js:L578-L598`).
pub fn eye_scale_offsets(eyes: &[([f64; 6], f64, f64)], eye_scale: f64) -> Vec<(f64, f64)> {
    let mut zeros = vec![(0.0, 0.0); eyes.len()];
    if !eye_scale.is_finite() || (eye_scale - 1.0).abs() <= 1e-9 || eyes.is_empty() {
        return zeros;
    }
    let n = eyes.len() as f64;
    let mut mx = 0.0;
    let mut my = 0.0;
    for (m, _, _) in eyes {
        mx += m[4] / n;
        my += m[5] / n;
    }
    let dist = mx.hypot(my);
    if dist < 1e-6 {
        return zeros;
    }
    let ux = mx / dist;
    let uy = my / dist;
    let mut max_proj = f64::NEG_INFINITY;
    for &(m, w, h) in eyes {
        let ext = ((w * 0.5) * (m[0] * ux + m[1] * uy)).hypot((h * 0.5) * (m[2] * ux + m[3] * uy));
        max_proj = max_proj.max(m[4] * ux + m[5] * uy + ext);
    }
    let ax = mx + (max_proj - dist) * ux;
    let ay = my + (max_proj - dist) * uy;
    for (out, &(m, _, _)) in zeros.iter_mut().zip(eyes.iter()) {
        *out = (
            (eye_scale - 1.0) * (m[4] - ax),
            (eye_scale - 1.0) * (m[5] - ay),
        );
    }
    zeros
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PlushLook {
    pub yaw: f64,
    pub pitch: f64,
    pub mix: f64,
    pub spin: f64,
    pub wander: f64,
    pub blink: Option<f64>,
}

pub const REST_PLUSH_LOOK: PlushLook = PlushLook {
    yaw: 0.0,
    pitch: 0.0,
    mix: 0.0,
    spin: 0.0,
    wander: 0.4,
    blink: None,
};

pub const THINK_PLUSH_LOOK: PlushLook = PlushLook {
    yaw: 18.0,
    pitch: 22.0,
    mix: 1.0,
    spin: 0.0,
    wander: 0.4,
    blink: None,
};

pub const ASLEEP_PLUSH_LOOK: PlushLook = PlushLook {
    yaw: 0.0,
    pitch: 0.0,
    mix: 0.0,
    spin: 0.0,
    wander: 0.15,
    blink: Some(0.0),
};

pub const fn engine_state_of(state: PlushState) -> BloubParametricState {
    match state {
        PlushState::Idle | PlushState::Thinking | PlushState::Asleep | PlushState::Failed => {
            BloubParametricState::Idle
        }
        PlushState::Wink => BloubParametricState::Wink,
        PlushState::Wide => BloubParametricState::Wide,
        PlushState::Notify => BloubParametricState::Notify,
    }
}

pub const fn morph_duration_of(state: PlushState) -> f64 {
    match state {
        PlushState::Idle | PlushState::Failed => 0.45,
        PlushState::Thinking => 0.40,
        PlushState::Wink => 0.30,
        PlushState::Wide => 0.55,
        PlushState::Notify | PlushState::Asleep => 0.50,
    }
}

pub const fn look_of(state: PlushState) -> PlushLook {
    match state {
        PlushState::Thinking => THINK_PLUSH_LOOK,
        PlushState::Asleep => ASLEEP_PLUSH_LOOK,
        _ => REST_PLUSH_LOOK,
    }
}

pub fn shake_deg_at(elapsed_sec: f64) -> f64 {
    if elapsed_sec <= 0.0 || elapsed_sec >= SHAKE_SEC {
        0.0
    } else {
        SHAKE_YAW_DEG
            * (2.0 * TAU * elapsed_sec / SHAKE_SEC).sin()
            * (PI * elapsed_sec / SHAKE_SEC).sin()
    }
}

pub fn enter_look(from: PlushLook, state: PlushState, elapsed_sec: f64) -> PlushLook {
    let to = look_of(state);
    let t = ease_out_quint(clamp01(elapsed_sec / morph_duration_of(state)));
    let blink = if from.blink.is_some() || to.blink.is_some() {
        Some(lerp(from.blink.unwrap_or(1.0), to.blink.unwrap_or(1.0), t))
    } else {
        None
    };
    let mut spin = lerp(from.spin, to.spin, t);
    if state == PlushState::Failed {
        spin += shake_deg_at(elapsed_sec);
    }
    PlushLook {
        yaw: lerp(from.yaw, to.yaw, t),
        pitch: lerp(from.pitch, to.pitch, t),
        mix: lerp(from.mix, to.mix, t),
        spin,
        wander: lerp(from.wander, to.wander, t),
        blink,
    }
}

pub fn asleep_face() -> ExpressionDef {
    let sleepy = expression_def(BloubExpression::Somnolent);
    let eye = EyeSpec {
        w: 0.30,
        h: 0.089,
        tilt: 0.0,
        open: 1.0,
    };
    ExpressionDef {
        id: BloubExpression::Somnolent,
        gaze: sleepy.gaze,
        split: sleepy.split,
        eyes: [eye, eye],
    }
}

pub fn failed_face(base: &ExpressionDef) -> ExpressionDef {
    let sad = expression_def(BloubExpression::Triste);
    let pick = usize::from(base.eyes[1].w * base.eyes[1].h > base.eyes[0].w * base.eyes[0].h);
    let chosen = base.eyes[pick];
    let ratio = chosen.w / chosen.h.max(1e-9);
    let h = if ratio > 0.6 && ratio < 1.7 {
        chosen.w / 1.8
    } else {
        chosen.h
    };
    ExpressionDef {
        id: BloubExpression::Triste,
        gaze: sad.gaze,
        split: base.split,
        eyes: [
            EyeSpec {
                w: chosen.w,
                h,
                tilt: sad.eyes[0].tilt,
                open: 1.0,
            },
            EyeSpec {
                w: chosen.w,
                h,
                tilt: sad.eyes[1].tilt,
                open: 1.0,
            },
        ],
    }
}

pub fn failed_symmetric_pads(pads: [PlushPadSpec; 2], base: &ExpressionDef) -> [PlushPadSpec; 2] {
    let pick = usize::from(base.eyes[1].w * base.eyes[1].h > base.eyes[0].w * base.eyes[0].h);
    let chosen = pads[pick];
    [
        PlushPadSpec {
            dx: pads[0].dx,
            dy: pads[0].dy,
            ..chosen
        },
        PlushPadSpec {
            dx: pads[1].dx,
            dy: pads[1].dy,
            ..chosen
        },
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DecorTrack {
    pub phase: f64,
    pub at: f64,
    pub from: f64,
    pub on: bool,
    pub exit: f64,
}

impl DecorTrack {
    pub const OFF: Self = Self {
        phase: 0.0,
        at: f64::NEG_INFINITY,
        from: 0.0,
        on: false,
        exit: 1.0,
    };
    pub const SHOWN: Self = Self {
        phase: 0.0,
        at: f64::NEG_INFINITY,
        from: 1.0,
        on: true,
        exit: 1.0,
    };
}

pub fn decor_level(track: DecorTrack, now_sec: f64) -> f64 {
    let since = now_sec - track.at;
    if track.on {
        track.from + (1.0 - track.from) * ease_out_cubic(clamp01(since / EMERGE_SEC))
    } else {
        track.from * (1.0 - ease_out_quint(clamp01(since / track.exit.max(1e-6))))
    }
}

pub fn toggle_decor(
    track: DecorTrack,
    on: bool,
    now_sec: f64,
    next_state: PlushState,
) -> DecorTrack {
    if on == track.on {
        return track;
    }
    let level = decor_level(track, now_sec);
    DecorTrack {
        phase: if on && level < 0.001 {
            now_sec
        } else {
            track.phase
        },
        at: now_sec,
        from: level,
        on,
        exit: morph_duration_of(next_state),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PlushBall {
    pub x: f64,
    pub y: f64,
    pub size: f64,
    pub opacity: f64,
}

pub fn ball_box(x: f64, y: f64, r: f64, opacity: f64, unit: f64) -> PlushBall {
    let half = r / BALL_FILL;
    PlushBall {
        x: (x - half) * unit,
        y: (y - half) * unit,
        size: (2.0 * half) * unit,
        opacity,
    }
}

pub fn thinking_dots(track: DecorTrack, now_sec: f64) -> Vec<PlushBall> {
    const THINK_X: f64 = 0.62;
    const THINK_Y: f64 = -1.30;
    const THINK_SCALE: f64 = 0.60;
    const DOT_OFFSETS: [f64; 3] = [-0.557, -0.013, 0.532];
    const DOT_RADIUS: f64 = 0.165;
    const DOT_PULSE_PEAK: f64 = 1.25;

    let level = decor_level(track, now_sec);
    if level < 0.001 {
        return Vec::new();
    }
    DOT_OFFSETS
        .iter()
        .enumerate()
        .map(|(idx, &offset)| {
            let pulse = dot_pulse(now_sec - track.phase, idx);
            let r = DOT_RADIUS
                * THINK_SCALE
                * (1.0 + (DOT_PULSE_PEAK - 1.0) * pulse)
                * (0.5 + 0.5 * level);
            ball_box(
                THINK_X + offset * THINK_SCALE,
                THINK_Y,
                r,
                level * (0.55 + 0.45 * pulse),
                RAYON,
            )
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PlushZ {
    pub x: f64,
    pub y: f64,
    pub half: f64,
    pub width: f64,
    pub opacity: f64,
}

pub fn sleep_zs(track: DecorTrack, now_sec: f64) -> Vec<PlushZ> {
    const Z_LIFE: f64 = 3.0;
    const Z_COUNT: usize = 3;
    const Z_FROM_X: f64 = 0.55;
    const Z_FROM_Y: f64 = -0.74;
    const Z_TO_X: f64 = 1.25;
    const Z_TO_Y: f64 = -1.38;
    const Z_SIZE_MIN: f64 = 0.10;
    const Z_SIZE_MAX: f64 = 0.20;
    const Z_STROKE_RATIO: f64 = 0.24;

    let level = decor_level(track, now_sec);
    if level < 0.001 {
        return Vec::new();
    }
    let mut zs = Vec::with_capacity(Z_COUNT);
    for idx in 0..Z_COUNT {
        let raw = (now_sec - track.phase) / Z_LIFE - (idx as f64) / (Z_COUNT as f64);
        let life = ((raw % 1.0) + 1.0) % 1.0;
        let opacity = clamp01(life / 0.15) * clamp01((1.0 - life) / 0.45) * level;
        if opacity < 0.001 {
            continue;
        }
        let size = lerp(Z_SIZE_MIN, Z_SIZE_MAX, life) * RAYON;
        zs.push(PlushZ {
            x: (lerp(Z_FROM_X, Z_TO_X, life) + (life * TAU).sin() * 0.04) * RAYON,
            y: lerp(Z_FROM_Y, Z_TO_Y, life) * RAYON,
            half: size * 0.5,
            width: size * Z_STROKE_RATIO,
            opacity,
        });
    }
    zs
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransitionBodyStage {
    Avant,
    Apres,
    Deux,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PlushTransitionSample {
    pub corps: TransitionBodyStage,
    pub melange: f64,
    pub sx: f64,
    pub sy: f64,
    pub bascule: bool,
    pub fini: bool,
}

pub const fn transition_duration(transition: PlushTransition) -> f64 {
    match transition {
        PlushTransition::Cut | PlushTransition::Warp | PlushTransition::Dissolve => SHAPE_MORPH_SEC,
        PlushTransition::Flip => SHAPE_MORPH_SEC * 2.0,
        PlushTransition::Pop => POP_SHRINK_SEC + POP_GROW_SEC,
    }
}

/// Evaluates all 5 body transitions (`pe`, `plush.js:L222-L275`).
pub fn sample_transition(transition: PlushTransition, elapsed_sec: f64) -> PlushTransitionSample {
    if elapsed_sec < 0.0 {
        return PlushTransitionSample {
            corps: TransitionBodyStage::Avant,
            melange: 0.0,
            sx: 1.0,
            sy: 1.0,
            bascule: false,
            fini: false,
        };
    }
    let dur = transition_duration(transition);
    if elapsed_sec >= dur {
        return PlushTransitionSample {
            corps: TransitionBodyStage::Apres,
            melange: 1.0,
            sx: 1.0,
            sy: 1.0,
            bascule: true,
            fini: true,
        };
    }
    let r = elapsed_sec / dur;
    match transition {
        PlushTransition::Cut => PlushTransitionSample {
            corps: TransitionBodyStage::Apres,
            melange: 1.0,
            sx: 1.0,
            sy: 1.0,
            bascule: true,
            fini: false,
        },
        PlushTransition::Warp | PlushTransition::Dissolve => PlushTransitionSample {
            corps: TransitionBodyStage::Deux,
            melange: ease_out_quint(r),
            sx: 1.0,
            sy: 1.0,
            bascule: true,
            fini: false,
        },
        PlushTransition::Flip => {
            let e = ease_in_out_cubic(r);
            let swapped = e >= 0.5;
            PlushTransitionSample {
                corps: if swapped {
                    TransitionBodyStage::Apres
                } else {
                    TransitionBodyStage::Avant
                },
                melange: if swapped { 1.0 } else { 0.0 },
                sx: (PI * e).cos().abs(),
                sy: 1.0,
                bascule: swapped,
                fini: false,
            }
        }
        PlushTransition::Pop => {
            if elapsed_sec < POP_SHRINK_SEC {
                let s = 1.0 - ease_in_out_cubic(elapsed_sec / POP_SHRINK_SEC);
                PlushTransitionSample {
                    corps: TransitionBodyStage::Avant,
                    melange: 0.0,
                    sx: s,
                    sy: s,
                    bascule: false,
                    fini: false,
                }
            } else {
                let e = elapsed_sec - POP_SHRINK_SEC;
                let u = clamp01(e / POP_GROW_SEC);
                let overshoot = if e < POP_GROW_SEC {
                    1.0 + 0.14 * (PI * u).sin() * (1.0 - 0.35 * u)
                } else {
                    1.0
                };
                let s = ease_out_quint(u) * overshoot;
                PlushTransitionSample {
                    corps: TransitionBodyStage::Apres,
                    melange: 1.0,
                    sx: s,
                    sy: s,
                    bascule: true,
                    fini: false,
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct PlushClosedArc {
    pub w: f64,
    pub stroke_width: f64,
    pub bend_y: f64,
    pub opacity: f64,
    pub color: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlushEyeLayer {
    pub transform: ComposedEyeTransform,
    pub pad: PlushPadSpec,
    pub fade_from_pad: Option<PlushPadSpec>,
    pub fade_from_pieces: Vec<PlushPiece>,
    pub pad_fade: f64,
    pub inner_unsquash: Option<[f64; 6]>,
    pub pieces: Vec<PlushPiece>,
    pub pad_opacity: f64,
    pub translate_x: f64,
    pub translate_y: f64,
    pub lid: Option<PlushLidMask>,
    pub closed_arc: Option<PlushClosedArc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlushFrameSample {
    pub character: Option<PlushCharacterId>,
    pub shape: EngineShapeId,
    pub state: PlushState,
    pub expression: BloubExpression,
    pub ink_hex: String,
    pub time_sec: f64,
    pub body_alpha: f64,
    pub breath_sy: f64,
    pub body_path: String,
    pub silhouette: Silhouette,
    pub gaze: GazeAngles,
    pub split: f64,
    pub zero_clipping: bool,
    pub eye_scale: f64,
    pub pad_blend: &'static str,
    pub eyes: [PlushEyeLayer; 2],
    pub busy_dots: Vec<PlushBall>,
    pub notify_color: Option<&'static str>,
    pub notif_ball: Option<PlushBall>,
    pub sleep_zs: Vec<PlushZ>,
    pub shake_deg: f64,
    pub transition: PlushTransition,
    pub transition_elapsed_sec: f64,
    pub transition_sample: PlushTransitionSample,
    pub avant_body_asset: String,
    pub avant_ink_hex: Option<String>,
    pub avant_radii: [f64; 64],
    pub apres_body_asset: String,
    pub apres_ink_hex: Option<String>,
    pub apres_radii: [f64; 64],
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BodyTarget {
    pub(crate) key: String,
    pub(crate) character: Option<PlushCharacterId>,
    pub(crate) shape: EngineShapeId,
    pub(crate) body_asset: String,
    pub(crate) tint_hex: Option<String>,
    pub(crate) ink_hex: String,
    pub(crate) pads: [PlushPadSpec; 2],
    pub(crate) radii: [f64; 64],
}

impl BodyTarget {
    pub(crate) fn from_config(
        character: Option<PlushCharacterId>,
        shape: EngineShapeId,
        color_hex: &str,
    ) -> Self {
        if let Some(ch) = character {
            let spec = ch.spec();
            let radii = engine_shape_radii(spec.engine_shape);
            return Self {
                key: format!("char:{}", ch.as_str()),
                character: Some(ch),
                shape: spec.engine_shape,
                body_asset: spec.body_asset.to_owned(),
                tint_hex: None,
                ink_hex: spec.ink.to_owned(),
                pads: [spec.left_pad, spec.right_pad],
                radii,
            };
        }
        let ink_hex = resolve_ink_hex(color_hex);
        let body_asset = shape_body_asset(shape).to_owned();
        let radii = engine_shape_radii(shape);
        Self {
            key: format!("{ink_hex}|{body_asset}"),
            character: None,
            shape,
            body_asset,
            tint_hex: Some(ink_hex.clone()),
            ink_hex,
            pads: [GENERIC_PAD, GENERIC_PAD],
            radii,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PadFadeState {
    pub(crate) from_pads: Option<[PlushPadSpec; 2]>,
    pub(crate) at: f64,
    pub(crate) start: f64,
}

impl PadFadeState {
    pub(crate) const NONE: Self = Self {
        from_pads: None,
        at: f64::NEG_INFINITY,
        start: 1.0,
    };

    pub(crate) fn progress(self, now_sec: f64) -> f64 {
        if self.from_pads.is_some() {
            self.start
                + (1.0 - self.start)
                    * ease_out_quint(clamp01((now_sec - self.at) / SHAPE_MORPH_SEC))
        } else {
            1.0
        }
    }
}
