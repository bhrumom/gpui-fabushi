//! Pure-Rust 15-state pose evaluator, pose blending, and sub-pixel filter.

use std::f64::consts::{PI, TAU};

use openbot_contracts::{BloubParametricState, EngineShapeId};

use super::bot_engine_pose::*;
use super::eyefit_data::{ComposedEyeTransform, ExpressionDef, EyeSpec, GazeAngles};
use super::silhouettes::{
    alert_bar_silhouette, exclaim_bar_silhouette, lerp_silhouette, play_triangle_silhouette,
    Silhouette, ALERT_DROP_PATH, COMET_DOT, DOT_PEAK, DOT_R, DOT_X, PROFILE_EGG, PROFILE_HEXAGON,
    VIEW_BOX,
};

pub(crate) fn eval_state_raw_pose(state: BloubParametricState, elapsed: f64) -> RawPose {
    let e = elapsed.max(0.0);
    match state {
        BloubParametricState::Idle => RawPose::default(),
        BloubParametricState::Thinking => {
            let mid_p = dot_pulse(e, 1);
            let spread = 0.3 + 0.7 * ease_out_cubic((e / 0.3).clamp(0.0, 1.0));
            let center_r = DOT_R * (1.0 + (DOT_PEAK - 1.0) * mid_p);
            let mut dots = Vec::with_capacity(2);
            for idx in [0usize, 2usize] {
                let rp = dot_pulse(e, idx);
                dots.push(DotSample {
                    x: DOT_X[idx] * spread,
                    y: 0.0,
                    r: DOT_R * (1.0 + (DOT_PEAK - 1.0) * rp),
                    opacity: 0.55 + 0.45 * rp,
                    depth: None,
                    d: None,
                    rot_deg: 0.0,
                });
            }
            RawPose {
                sil: Silhouette {
                    radii: [center_r; 64],
                    cx: DOT_X[1],
                    ..Silhouette::default()
                },
                eye_alpha: 0.0,
                dots,
                ..RawPose::default()
            }
        }
        BloubParametricState::Wink => RawPose {
            gaze: GazeAngles {
                yaw: -5.37,
                pitch: 4.55,
                roll: 6.7,
            },
            split: 16.25,
            eyes: [
                EyeSpec::new(0.236, 0.464, 0.0, 1.0),
                EyeSpec::new(0.447, 0.089, 0.0, 1.0),
            ],
            ..RawPose::default()
        },
        BloubParametricState::Wide => RawPose {
            gaze: GazeAngles {
                yaw: 6.92,
                pitch: -21.96,
                roll: 11.6,
            },
            split: 18.43,
            eyes: sym_open_eyes(0.356, 0.875),
            ..RawPose::default()
        },
        BloubParametricState::Alert => {
            let t = (e / 1.5).clamp(0.0, 1.0);
            let n = ease_in_out_cubic(t) * 0.82 - 0.087;
            let r = if e > 1.6 {
                ((e - 1.6) / 0.4).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let cx = n * (1.0 - r) + 0.1 * r;
            let osc = (e * 2.5 * TAU).sin() * 0.005;
            let rot = 17.7_f64.to_radians();
            RawPose {
                sil: alert_bar_silhouette(rot, cx, -0.325 - osc),
                eye_alpha: 0.0,
                dots: vec![DotSample {
                    x: cx - rot.sin() * 0.58,
                    y: -0.325 + rot.cos() * 0.58 + osc * 2.8,
                    r: 0.118,
                    opacity: 1.0,
                    depth: None,
                    d: Some(ALERT_DROP_PATH.clone()),
                    rot_deg: 17.7,
                }],
                ..RawPose::default()
            }
        }
        BloubParametricState::Notify => {
            let t = (e / 0.45).clamp(0.0, 1.0);
            let pop = 1.0 + 0.14 * (t * PI).sin() * (1.0 - t * 0.35);
            let r = 0.15 * if t < 1.0 { pop } else { 1.0 };
            let ang = (-42.0_f64).to_radians();
            RawPose {
                gaze: GazeAngles {
                    yaw: -21.94,
                    pitch: -5.82,
                    roll: -12.2,
                },
                split: 18.89,
                eyes: sym_open_eyes(0.505, 0.498),
                notif: Some(NotifSample {
                    x: ang.cos() * 1.003,
                    y: ang.sin() * 1.003,
                    r,
                    notch: r + 0.054,
                }),
                ..RawPose::default()
            }
        }
        BloubParametricState::Exclaim => RawPose {
            sil: exclaim_bar_silhouette(),
            eye_alpha: 0.0,
            dots: vec![DotSample {
                x: -0.012,
                y: 0.526,
                r: 0.113,
                opacity: 1.0,
                depth: None,
                d: None,
                rot_deg: 0.0,
            }],
            ..RawPose::default()
        },
        BloubParametricState::Sleep => RawPose {
            sil: Silhouette {
                radii: [0.1585; 64],
                cy: 0.11 + ((TAU / 0.6) * e).sin() * 0.19,
                ..Silhouette::default()
            },
            eye_alpha: 0.0,
            ..RawPose::default()
        },
        BloubParametricState::Egg => RawPose {
            sil: Silhouette::from_radii(PROFILE_EGG),
            gaze: GazeAngles {
                yaw: 19.97,
                pitch: 26.01,
                roll: -17.1,
            },
            split: 11.07,
            eyes: sym_open_eyes(0.164, 0.385),
            ..RawPose::default()
        },
        BloubParametricState::Hexagon => RawPose {
            sil: Silhouette::from_radii(PROFILE_HEXAGON),
            gaze: GazeAngles {
                yaw: 23.11,
                pitch: 24.42,
                roll: -13.3,
            },
            split: 13.37,
            eyes: sym_open_eyes(0.177, 0.411),
            ..RawPose::default()
        },
        BloubParametricState::Play => {
            let op = (e / 0.35).clamp(0.0, 1.0) * ((2.2 - e) / 0.5).clamp(0.0, 1.0);
            let arcs = SWOOSH
                .iter()
                .enumerate()
                .map(|(k, &s)| RawArcSpec {
                    id: format!("sw{k}"),
                    seed: OrbitalArcSeed {
                        cx: 0.45 - e * 0.42,
                        ..s
                    },
                    t: e,
                    opacity: op,
                })
                .collect();
            RawPose {
                sil: play_triangle_silhouette(0.0),
                gaze: GazeAngles {
                    yaw: 12.0,
                    pitch: -8.0,
                    roll: -6.0,
                },
                split: 15.0,
                eyes: sym_open_eyes(0.18, 0.34),
                arcs,
                ..RawPose::default()
            }
        }
        BloubParametricState::Orbit => {
            let t = ease_in_out_cubic((e / 0.35).clamp(0.0, 1.0));
            let rot = -TAU * 1.25 * e * t;
            let r = ease_in_out_cubic(((e - 1.6) / 0.9).clamp(0.0, 1.0));
            let tri = play_triangle_silhouette(rot);
            let mut radii = [0.0; 64];
            for i in 0..64 {
                radii[i] = tri.radii[i] + (1.0 - tri.radii[i]) * r;
            }
            let s = (e / 0.8).clamp(0.0, 1.0) * ((3.6 - e) / 0.9).clamp(0.0, 1.0);
            let arcs = RINGS
                .iter()
                .enumerate()
                .map(|(k, &rg)| RawArcSpec {
                    id: format!("rg{k}"),
                    seed: rg,
                    t: e,
                    opacity: s * ((e - (k as f64) * 0.13) / 0.3).clamp(0.0, 1.0),
                })
                .collect();
            RawPose {
                sil: Silhouette {
                    radii,
                    rot,
                    cx: tri.cx * (1.0 - r),
                    cy: tri.cy * (1.0 - r),
                    sx: 1.0,
                    sy: 1.0,
                },
                gaze: GazeAngles {
                    yaw: 28.49 + (e * 6.5).sin() * 65.0 * (1.0 - r),
                    pitch: -4.0 + r * 32.0,
                    roll: -13.0,
                },
                eyes: sym_open_eyes(0.18, 0.34 + r * 0.07),
                arcs,
                ..RawPose::default()
            }
        }
        BloubParametricState::Swirl => {
            let arcs = RINGS[..3]
                .iter()
                .enumerate()
                .map(|(k, &rg)| RawArcSpec {
                    id: format!("sw{k}"),
                    seed: rg,
                    t: e,
                    opacity: ((e - (k as f64) * 0.06) / 0.14).clamp(0.0, 1.0)
                        * ((1.22 - e) / 0.34).clamp(0.0, 1.0),
                })
                .collect();
            RawPose {
                arcs,
                ..RawPose::default()
            }
        }
        BloubParametricState::Burst => {
            let t = 1.0 - 0.834 * ease_out_quint((e / 0.7).clamp(0.0, 1.0));
            let n = ease_out_quint(((e - 1.7) / 0.7).clamp(0.0, 1.0));
            RawPose {
                sil: Silhouette::circle(t + (1.0 - t) * n),
                eye_alpha: ((e - 1.85) / 0.4).clamp(0.0, 1.0),
                dots: sample_burst_dots(e),
                dots_behind: true,
                ..RawPose::default()
            }
        }
        BloubParametricState::Comet => {
            let t = 1.0 - (1.0 - COMET_DOT) * ease_out_quint((e / 0.55).clamp(0.0, 1.0));
            let n = ease_out_quint(((e - 1.85) / 0.6).clamp(0.0, 1.0));
            let op = ((e - 0.15) / 0.25).clamp(0.0, 1.0) * ((1.95 - e) / 0.3).clamp(0.0, 1.0);
            let arcs = COMET_RIBBONS
                .iter()
                .enumerate()
                .map(|(k, &cm)| RawArcSpec {
                    id: format!("cm{k}"),
                    seed: cm,
                    t: e,
                    opacity: op,
                })
                .collect();
            RawPose {
                sil: Silhouette {
                    radii: [t + (1.0 - t) * n; 64],
                    cy: (((e / 1.7).clamp(0.0, 1.0)) * PI).sin() * 0.035,
                    ..Silhouette::default()
                },
                eye_alpha: ((e - 2.0) / 0.35).clamp(0.0, 1.0),
                arcs,
                ..RawPose::default()
            }
        }
    }
}

pub(crate) fn blend_raw_pose(a: &RawPose, b: &RawPose, n: f64) -> RawPose {
    let lerp = |u: f64, v: f64| u + (v - u) * n;
    let blend_eye = |ea: EyeSpec, eb: EyeSpec| EyeSpec {
        w: lerp(ea.w, eb.w),
        h: lerp(ea.h, eb.h),
        tilt: lerp(ea.tilt, eb.tilt),
        open: lerp(ea.open, eb.open),
    };
    let mut dots = Vec::with_capacity(a.dots.len() + b.dots.len());
    for d in &a.dots {
        let mut c = d.clone();
        c.opacity *= 1.0 - n;
        if c.opacity > 1e-4 {
            dots.push(c);
        }
    }
    for d in &b.dots {
        let mut c = d.clone();
        c.opacity *= n;
        if c.opacity > 1e-4 {
            dots.push(c);
        }
    }
    let mut arcs = Vec::with_capacity(a.arcs.len() + b.arcs.len());
    for arc in &a.arcs {
        let op = arc.opacity * (1.0 - n);
        if op > 1e-4 {
            arcs.push(RawArcSpec {
                id: format!("a{}", arc.id),
                seed: arc.seed,
                t: arc.t,
                opacity: op,
            });
        }
    }
    for arc in &b.arcs {
        let op = arc.opacity * n;
        if op > 1e-4 {
            arcs.push(RawArcSpec {
                id: format!("b{}", arc.id),
                seed: arc.seed,
                t: arc.t,
                opacity: op,
            });
        }
    }
    RawPose {
        sil: lerp_silhouette(&a.sil, &b.sil, n),
        off_x: lerp(a.off_x, b.off_x),
        off_y: lerp(a.off_y, b.off_y),
        gaze: GazeAngles {
            yaw: lerp(a.gaze.yaw, b.gaze.yaw),
            pitch: lerp(a.gaze.pitch, b.gaze.pitch),
            roll: lerp(a.gaze.roll, b.gaze.roll),
        },
        split: lerp(a.split, b.split),
        eyes: [
            blend_eye(a.eyes[0], b.eyes[0]),
            blend_eye(a.eyes[1], b.eyes[1]),
        ],
        eye_alpha: lerp(a.eye_alpha, b.eye_alpha),
        body_alpha: lerp(a.body_alpha, b.body_alpha),
        dots,
        arcs,
        notif: if n < 0.5 { a.notif } else { b.notif },
        dots_behind: if n < 0.5 {
            a.dots_behind
        } else {
            b.dots_behind
        },
    }
}

/// Sub-pixel jitter suppressor (`sous-pixel.ts`, `1/32` device pixel tolerance).
#[derive(Debug, Clone, Default)]
pub struct SubPixelFilter {
    previous: Option<[ComposedEyeTransform; 2]>,
}

impl SubPixelFilter {
    #[inline]
    pub const fn new() -> Self {
        Self { previous: None }
    }

    #[inline]
    pub fn reset(&mut self) {
        self.previous = None;
    }

    pub fn filter_eyes(
        &mut self,
        eyes: [ComposedEyeTransform; 2],
        device_pixel_width: f64,
    ) -> [ComposedEyeTransform; 2] {
        let Some(prev) = self.previous else {
            self.previous = Some(eyes);
            return eyes;
        };
        let px_w = device_pixel_width.max(1.0);
        let tolerance = (VIEW_BOX / px_w) * SUBPIXEL_FRACTION;
        let same_eye = |p: &ComposedEyeTransform, c: &ComposedEyeTransform| -> bool {
            if p.culled != c.culled
                || (p.alpha - c.alpha).abs() > 1e-6
                || (p.w - c.w).abs() > 1e-6
                || (p.h - c.h).abs() > 1e-6
                || (p.open - c.open).abs() > 1e-6
                || (p.rest_open - c.rest_open).abs() > 1e-6
            {
                return false;
            }
            if c.culled {
                return true;
            }
            let ax = c.w * 0.75;
            let ay = c.h * 0.75;
            let da = (c.matrix[0] - p.matrix[0]).abs();
            let db = (c.matrix[1] - p.matrix[1]).abs();
            let dc = (c.matrix[2] - p.matrix[2]).abs();
            let dd = (c.matrix[3] - p.matrix[3]).abs();
            let dtx = (c.matrix[4] - p.matrix[4]).abs();
            let dty = (c.matrix[5] - p.matrix[5]).abs();
            (da * ax + dc * ay + dtx).hypot(db * ax + dd * ay + dty) <= tolerance
        };

        if same_eye(&prev[0], &eyes[0]) && same_eye(&prev[1], &eyes[1]) {
            prev
        } else {
            self.previous = Some(eyes);
            eyes
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ExprWeight {
    pub(crate) face: ExpressionDef,
    pub(crate) custom: bool,
    pub(crate) poids: f64,
}

#[derive(Debug, Clone)]
pub(crate) struct ShapeWeight {
    pub(crate) shape: EngineShapeId,
    pub(crate) poids: f64,
}

