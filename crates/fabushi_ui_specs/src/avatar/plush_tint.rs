//! Pure-Rust plush felt sRGB-linear `tint_ramp`, character specs, eye pad pieces & lid math.

use crate::contracts::avatar::{BloubColorId, BloubShape, EngineShapeId};
use serde::{Deserialize, Serialize};

use super::eyefit_data::{EyeSpec, GazeAngles};
use super::silhouettes::NOTIF_BLUE;

pub const PLUSH_BODY_SCALE: f64 = 1.15;
pub const NOTIFY_COLOR: &str = NOTIF_BLUE;
pub const CLOSED_EYE_COLOR: &str = "#1c1a1d";
pub const CLOSED_EYE_BEND: f64 = 0.42;
pub const CLOSED_EYE_STROKE: f64 = 0.20;
pub const FACE_CHOICE_EYE_SCALE: f64 = 1.25;
pub const SMALL_AVATAR_EYE_SCALE_MAX: f64 = 1.30;
pub const BALL_FILL: f64 = 0.8;
pub const BLINK_CLOSED: f64 = 0.06;
pub const LID_FRINGE: f64 = 30.0 / 205.0;
pub const LID_SOFT: f64 = 0.1;
pub const LID_BANDS: usize = 4;
pub const PAD_BLEND_MODE: &str = "plus-lighter";

const GREY_REF: f64 = 0.55;
const TINT_GAMMA: f64 = 0.6;
const TINT_SHEEN: f64 = 0.08;
const PAD_BAR_RATIO: f64 = 0.5;

pub const fn shape_body_asset(shape: EngineShapeId) -> &'static str {
    match shape {
        EngineShapeId::Cercle => "bloub/forme-cercle.webp",
        EngineShapeId::Galet => "bloub/forme-galet.webp",
        EngineShapeId::Squircle => "bloub/forme-squircle.webp",
        EngineShapeId::Capsule => "bloub/forme-capsule.webp",
        EngineShapeId::Triangle => "bloub/forme-triangle.webp",
        EngineShapeId::Hexagone => "bloub/forme-hexagone.webp",
        EngineShapeId::Nuage => "bloub/forme-nuage.webp",
        EngineShapeId::Goutte => "bloub/forme-goutte.webp",
        EngineShapeId::Carre => "bloub/forme-carre.webp",
        EngineShapeId::Losange => "bloub/forme-losange.webp",
        EngineShapeId::Pentagone => "bloub/forme-pentagone.webp",
        EngineShapeId::Fantome => "bloub/forme-fantome.webp",
        EngineShapeId::Meduse => "bloub/forme-meduse.webp",
        EngineShapeId::Poulpe => "bloub/forme-poulpe.webp",
    }
}

pub fn srgb_to_linear(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
pub fn linear_to_srgb(v: f64) -> f64 {
    if v <= 0.0031308 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

pub fn resolve_ink_hex(raw: &str) -> String {
    let trimmed = raw.trim();
    for named in BloubColorId::ALL {
        let named_hex = named.hex();
        let named_id = match named {
            BloubColorId::Encre => "encre",
            BloubColorId::Brun => "brun",
            BloubColorId::Rouge => "rouge",
            BloubColorId::Orange => "orange",
            BloubColorId::Ambre => "ambre",
            BloubColorId::Vert => "vert",
            BloubColorId::Turquoise => "turquoise",
            BloubColorId::Bleu => "bleu",
            BloubColorId::Violet => "violet",
            BloubColorId::Rose => "rose",
            BloubColorId::Gris => "gris",
            BloubColorId::Creme => "creme",
        };
        if trimmed.eq_ignore_ascii_case(named_id) {
            return named_hex.to_owned();
        }
    }
    let hex_digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex_digits.len() >= 6 && hex_digits.as_bytes()[..6].iter().all(u8::is_ascii_hexdigit) {
        return format!("#{}", hex_digits[..6].to_ascii_lowercase());
    }
    BloubColorId::Encre.hex().to_owned()
}

pub fn parse_hex_rgb(hex: &str) -> [u8; 3] {
    let resolved = resolve_ink_hex(hex);
    let digits = &resolved[1..7];
    let r = u8::from_str_radix(&digits[0..2], 16).unwrap_or(10);
    let g = u8::from_str_radix(&digits[2..4], 16).unwrap_or(10);
    let b = u8::from_str_radix(&digits[4..6], 16).unwrap_or(12);
    [r, g, b]
}

/// Exact 256×4 sRGB<->Linear felt tint ramp (`plush.js:L923-L945`, `plush-felt.ts:L393-L413`).
pub fn tint_ramp(hex: &str) -> [[u8; 4]; 256] {
    let [r8, g8, b8] = parse_hex_rgb(hex);
    let ink = [
        srgb_to_linear(f64::from(r8) / 255.0),
        srgb_to_linear(f64::from(g8) / 255.0),
        srgb_to_linear(f64::from(b8) / 255.0),
    ];
    let median = srgb_to_linear(GREY_REF);
    let sheen_span = 1.0_f64 - GREY_REF;
    let mut ramp = [[0_u8; 4]; 256];
    for (grey, out) in ramp.iter_mut().enumerate() {
        let gf = grey as f64 / 255.0;
        let light = (srgb_to_linear(gf) / median).powf(TINT_GAMMA);
        let sheen_val = TINT_SHEEN * ((gf - GREY_REF) / sheen_span).max(0.0).powi(2);
        for ch in 0..3 {
            let tinted = (ink[ch] * light).min(1.0);
            let srgb = linear_to_srgb(tinted + (1.0 - tinted) * sheen_val);
            out[ch] = (srgb * 255.0 + 0.5).floor().clamp(0.0, 255.0) as u8;
        }
        out[3] = 255;
    }
    ramp
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlushCharacterId {
    Nexo,
    Vita,
    Cloe,
    Malu,
    Yoshi,
    Fred,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct PlushPadSpec {
    pub file_x: &'static str,
    pub file_y: &'static str,
    pub short: f64,
    pub kw: f64,
    pub kh: f64,
    pub dx: f64,
    pub dy: f64,
}

pub const GENERIC_PAD: PlushPadSpec = PlushPadSpec {
    file_x: "bloub/fred-oeil0-x.webp",
    file_y: "bloub/fred-oeil0-y.webp",
    short: 0.46,
    kw: 3.823213092207733,
    kh: 3.5378116570986435,
    dx: 0.0,
    dy: 0.0,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlushCharacterSpec {
    pub id: PlushCharacterId,
    pub shape: BloubShape,
    pub engine_shape: EngineShapeId,
    pub ink: &'static str,
    pub body_asset: &'static str,
    pub split: f64,
    pub gaze: GazeAngles,
    pub eyes: [EyeSpec; 2],
    pub left_pad: PlushPadSpec,
    pub right_pad: PlushPadSpec,
}

impl PlushCharacterId {
    pub const ALL: [Self; 6] = [
        Self::Nexo,
        Self::Vita,
        Self::Cloe,
        Self::Malu,
        Self::Yoshi,
        Self::Fred,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nexo => "nexo",
            Self::Vita => "vita",
            Self::Cloe => "cloe",
            Self::Malu => "malu",
            Self::Yoshi => "yoshi",
            Self::Fred => "fred",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "nexo" => Some(Self::Nexo),
            "vita" => Some(Self::Vita),
            "cloe" => Some(Self::Cloe),
            "malu" => Some(Self::Malu),
            "yoshi" => Some(Self::Yoshi),
            "fred" => Some(Self::Fred),
            _ => None,
        }
    }

    pub const fn spec(self) -> PlushCharacterSpec {
        match self {
            Self::Nexo => PlushCharacterSpec {
                id: Self::Nexo,
                shape: BloubShape::Squircle,
                engine_shape: EngineShapeId::Squircle,
                ink: "#e45206",
                body_asset: "bloub/nexo-corps.webp",
                split: 16.0,
                gaze: GazeAngles {
                    yaw: 1.0,
                    pitch: -7.0,
                    roll: -1.0,
                },
                eyes: [
                    EyeSpec {
                        w: 0.205,
                        h: 0.43,
                        tilt: -28.0,
                        open: 1.0,
                    },
                    EyeSpec {
                        w: 0.205,
                        h: 0.43,
                        tilt: 35.0,
                        open: 1.0,
                    },
                ],
                left_pad: PlushPadSpec {
                    file_x: "bloub/nexo-oeil0-x.webp",
                    file_y: "bloub/nexo-oeil0-y.webp",
                    short: 0.205,
                    kw: 4.1283081570996973,
                    kh: 4.4794212382739209,
                    dx: 0.035,
                    dy: -0.065,
                },
                right_pad: PlushPadSpec {
                    file_x: "bloub/nexo-oeil1-x.webp",
                    file_y: "bloub/nexo-oeil1-y.webp",
                    short: 0.205,
                    kw: 4.1283081570996973,
                    kh: 4.4794212382739209,
                    dx: -0.015,
                    dy: -0.058,
                },
            },
            Self::Vita => PlushCharacterSpec {
                id: Self::Vita,
                shape: BloubShape::Hexagone,
                engine_shape: EngineShapeId::Hexagone,
                ink: "#22c377",
                body_asset: "bloub/vita-corps.webp",
                split: 17.0,
                gaze: GazeAngles {
                    yaw: -4.0,
                    pitch: 5.0,
                    roll: 8.0,
                },
                eyes: [
                    EyeSpec {
                        w: 0.27,
                        h: 0.51,
                        tilt: 3.0,
                        open: 1.0,
                    },
                    EyeSpec {
                        w: 0.49,
                        h: 0.13,
                        tilt: -4.0,
                        open: 1.0,
                    },
                ],
                left_pad: PlushPadSpec {
                    file_x: "bloub/vita-oeil0-x.webp",
                    file_y: "bloub/vita-oeil0-y.webp",
                    short: 0.27,
                    kw: 4.0982228327723949,
                    kh: 4.1909039175755689,
                    dx: 0.034055756216271146,
                    dy: -0.05281578999623958,
                },
                right_pad: PlushPadSpec {
                    file_x: "bloub/vita-oeil1-x.webp",
                    file_y: "bloub/vita-oeil1-y.webp",
                    short: 0.13,
                    kw: 4.830250971433216,
                    kh: 5.4218004654231384,
                    dx: -0.026029860323685244,
                    dy: -0.05510519721699535,
                },
            },
            Self::Cloe => PlushCharacterSpec {
                id: Self::Cloe,
                shape: BloubShape::Triangle,
                engine_shape: EngineShapeId::Triangle,
                ink: "#df2986",
                body_asset: "bloub/cloe-corps.webp",
                split: 20.0,
                gaze: GazeAngles {
                    yaw: 3.0,
                    pitch: 16.0,
                    roll: 0.0,
                },
                eyes: [
                    EyeSpec {
                        w: 0.33,
                        h: 0.12,
                        tilt: 28.0,
                        open: 1.0,
                    },
                    EyeSpec {
                        w: 0.34,
                        h: 0.11,
                        tilt: -26.0,
                        open: 1.0,
                    },
                ],
                left_pad: PlushPadSpec {
                    file_x: "bloub/cloe-oeil0-x.webp",
                    file_y: "bloub/cloe-oeil0-y.webp",
                    short: 0.12,
                    kw: 4.3591111005767456,
                    kh: 4.7558467554000261,
                    dx: 0.024552162164021694,
                    dy: -0.038398427223289566,
                },
                right_pad: PlushPadSpec {
                    file_x: "bloub/cloe-oeil1-x.webp",
                    file_y: "bloub/cloe-oeil1-y.webp",
                    short: 0.11,
                    kw: 4.8426765322109722,
                    kh: 4.9374116644835961,
                    dx: -0.041541687753233185,
                    dy: -0.03950575553898529,
                },
            },
            Self::Malu => PlushCharacterSpec {
                id: Self::Malu,
                shape: BloubShape::Cercle,
                engine_shape: EngineShapeId::Cercle,
                ink: "#9a55ef",
                body_asset: "bloub/malu-corps.webp",
                split: 15.0,
                gaze: GazeAngles {
                    yaw: 9.0,
                    pitch: 4.0,
                    roll: -8.0,
                },
                eyes: [
                    EyeSpec {
                        w: 0.23,
                        h: 0.42,
                        tilt: -3.0,
                        open: 1.0,
                    },
                    EyeSpec {
                        w: 0.19,
                        h: 0.18,
                        tilt: 0.0,
                        open: 1.0,
                    },
                ],
                left_pad: PlushPadSpec {
                    file_x: "bloub/malu-oeil0-x.webp",
                    file_y: "bloub/malu-oeil0-y.webp",
                    short: 0.23,
                    kw: 4.6028828298850337,
                    kh: 4.3986407471813775,
                    dx: 0.009231984564124829,
                    dy: -0.0044476764477897265,
                },
                right_pad: PlushPadSpec {
                    file_x: "bloub/malu-oeil1-x.webp",
                    file_y: "bloub/malu-oeil1-y.webp",
                    short: 0.18,
                    kw: 4.5367971612046469,
                    kh: 4.78994535636234,
                    dx: -0.026116871314858032,
                    dy: 0.0003016649469345866,
                },
            },
            Self::Yoshi => PlushCharacterSpec {
                id: Self::Yoshi,
                shape: BloubShape::Capsule,
                engine_shape: EngineShapeId::Capsule,
                ink: "#e94741",
                body_asset: "bloub/yoshi-corps.webp",
                split: 18.0,
                gaze: GazeAngles {
                    yaw: 11.0,
                    pitch: 20.0,
                    roll: 2.0,
                },
                eyes: [
                    EyeSpec {
                        w: 0.30,
                        h: 0.16,
                        tilt: 17.0,
                        open: 1.0,
                    },
                    EyeSpec {
                        w: 0.31,
                        h: 0.15,
                        tilt: -18.0,
                        open: 1.0,
                    },
                ],
                left_pad: PlushPadSpec {
                    file_x: "bloub/yoshi-oeil0-x.webp",
                    file_y: "bloub/yoshi-oeil0-y.webp",
                    short: 0.16,
                    kw: 4.4544964102618136,
                    kh: 4.8481994100583039,
                    dx: 0.03916727618687797,
                    dy: 0.007869041986432974,
                },
                right_pad: PlushPadSpec {
                    file_x: "bloub/yoshi-oeil1-x.webp",
                    file_y: "bloub/yoshi-oeil1-y.webp",
                    short: 0.15,
                    kw: 4.7981785125489926,
                    kh: 5.2193861457491044,
                    dx: -0.028381687537700435,
                    dy: 0.012892774756514975,
                },
            },
            Self::Fred => PlushCharacterSpec {
                id: Self::Fred,
                shape: BloubShape::Hexagone,
                engine_shape: EngineShapeId::Hexagone,
                ink: "#efb428",
                body_asset: "bloub/fred-corps.webp",
                split: 21.0,
                gaze: GazeAngles {
                    yaw: 7.0,
                    pitch: -3.0,
                    roll: 0.0,
                },
                eyes: [
                    EyeSpec {
                        w: 0.46,
                        h: 0.50,
                        tilt: 0.0,
                        open: 1.0,
                    },
                    EyeSpec {
                        w: 0.48,
                        h: 0.50,
                        tilt: 0.0,
                        open: 1.0,
                    },
                ],
                left_pad: PlushPadSpec {
                    file_x: "bloub/fred-oeil0-x.webp",
                    file_y: "bloub/fred-oeil0-y.webp",
                    short: 0.46,
                    kw: 3.823213092207733,
                    kh: 3.5378116570986435,
                    dx: 0.039353114938410254,
                    dy: -0.035566855454058126,
                },
                right_pad: PlushPadSpec {
                    file_x: "bloub/fred-oeil1-x.webp",
                    file_y: "bloub/fred-oeil1-y.webp",
                    short: 0.48,
                    kw: 3.8659674576907657,
                    kh: 3.3799458008857739,
                    dx: -0.055407781997306026,
                    dy: -0.03778285688705488,
                },
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PadAxis {
    X,
    Y,
}

impl PadAxis {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X => "x",
            Self::Y => "y",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PlushPiece {
    pub src: PadAxis,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub sx: f64,
    pub sy: f64,
    pub sw: f64,
    pub sh: f64,
}

impl PlushPiece {
    pub fn view_box_str(&self) -> String {
        format!("{} {} {} {}", self.sx, self.sy, self.sw, self.sh)
    }
}

/// Rest capsule unprojection (`lt`, `plush.js:L605-L615`, `plush-felt.ts:L218-L226`).
pub fn rest_capsule(matrix: &[f64; 6], open: f64, rest: f64, w: f64, h: f64) -> (f64, f64) {
    if rest >= 1.0 || open <= 1e-9 {
        return (w, h);
    }
    let [a, b, c, d, _, _] = *matrix;
    let b_open = b / open;
    let d_open = d / open;
    let denom_w = a.hypot(b_open).max(1e-9);
    let denom_h = c.hypot(d_open).max(1e-9);
    (
        w * a.hypot(b_open * rest) / denom_w,
        h * c.hypot(d_open * rest) / denom_h,
    )
}

/// 9-slice felt eye capsule generator (`Ae`, `BAR = 0.5`, `plush.js:L450-L475`).
pub fn pad_pieces(pad: &PlushPadSpec, rw: f64, rh: f64) -> Vec<PlushPiece> {
    let short = rw.min(rh);
    if short <= 1e-9 {
        return Vec::new();
    }
    let lying = rw >= rh;
    let extra = (rw.max(rh) - short) * 0.5;
    let (round, across) = if lying {
        (pad.kw * short, pad.kh * short)
    } else {
        (pad.kh * short, pad.kw * short)
    };
    let bar = PAD_BAR_RATIO * short;
    let length = (round + 2.0 * bar).max(1e-9);
    let make_piece = |from: f64, to: f64, start: f64, end: f64| -> PlushPiece {
        if lying {
            PlushPiece {
                src: PadAxis::X,
                x: from,
                y: -across * 0.5,
                w: to - from,
                h: across,
                sx: start / length,
                sy: 0.0,
                sw: (end - start) / length,
                sh: 1.0,
            }
        } else {
            PlushPiece {
                src: PadAxis::Y,
                x: -across * 0.5,
                y: from,
                w: across,
                h: to - from,
                sx: 0.0,
                sy: start / length,
                sw: 1.0,
                sh: (end - start) / length,
            }
        }
    };
    let mut pieces = Vec::new();
    let mut push_pair = |from: f64, to: f64, start: f64, end: f64| {
        pieces.push(make_piece(from, to, start, end));
        pieces.push(make_piece(-to, -from, length - end, length - start));
    };
    let step = bar.max(extra / 3.0);
    let same_step = (step - bar).abs() <= 1e-12;
    if same_step {
        push_pair(
            -extra - round * 0.5,
            (-extra + bar).min(0.0),
            0.0,
            round * 0.5 + extra.min(bar),
        );
    } else {
        push_pair(-extra - round * 0.5, -extra, 0.0, round * 0.5);
    }
    let mut index = usize::from(same_step);
    while (index as f64) * step < extra - 1e-9 * short {
        let from = -extra + (index as f64) * step;
        let to = (from + step).min(0.0);
        let start = round * 0.5 + ((index % 2) as f64) * bar;
        push_pair(from, to, start, start + ((to - from) / step) * bar);
        index += 1;
    }
    pieces
}

pub fn pad_extent(pieces: &[PlushPiece]) -> (f64, f64) {
    let mut ex = 0.0_f64;
    let mut ey = 0.0_f64;
    for p in pieces {
        ex = ex.max(p.x.abs()).max((p.x + p.w).abs());
        ey = ey.max(p.y.abs()).max((p.y + p.h).abs());
    }
    (ex, ey)
}

/// Unsquash inverse Jacobian (`ct`, `plush.js:L600-L604`, `plush-felt.ts:L203-L216`).
pub fn unsquash_matrix(matrix: &[f64; 6], open: f64) -> Option<[f64; 6]> {
    if open >= 1.0 || open <= 1e-9 {
        return None;
    }
    let [a, b, c, d, _, _] = *matrix;
    let b_open = b / open;
    let d_open = d / open;
    let det = a * d - b * c;
    if det.abs() <= 1e-12 {
        return None;
    }
    Some([
        (d * a - c * b_open) / det,
        (a * b_open - b * a) / det,
        (d * c - c * d_open) / det,
        (a * d_open - b * c) / det,
        0.0,
        0.0,
    ])
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LidBand {
    pub w: f64,
    pub h: f64,
    pub r: f64,
    pub alpha: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlushLidMask {
    pub cx: f64,
    pub cy: f64,
    pub s: f64,
    pub bands: [LidBand; LID_BANDS],
}

#[inline]
pub(crate) fn clamp01(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
pub(crate) fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

#[inline]
pub(crate) fn ease_out_cubic(t: f64) -> f64 {
    let u = 1.0 - clamp01(t);
    1.0 - u * u * u
}

#[inline]
pub(crate) fn ease_in_out_cubic(t: f64) -> f64 {
    let u = clamp01(t);
    if u < 0.5 {
        4.0 * u * u * u
    } else {
        1.0 - (-2.0 * u + 2.0).powi(3) * 0.5
    }
}

#[inline]
pub(crate) fn ease_out_quint(t: f64) -> f64 {
    1.0 - (1.0 - clamp01(t)).powi(5)
}
