//! 3D spherical gaze basis, horizon culling/fade, 16 rest expressions, eye capsule paths,
//! and `LazyLock` 12-angle x 8-step binary-search contour `decalage` (`BloubBot-RRilvzPQ.js:L142-L399, L750-L753, L1356-L1524, L1750-L1766`).

use openbot_contracts::BloubExpression;
use serde::{Deserialize, Serialize};

use super::silhouettes::{fmt_svg_num, radius_at_angle, Silhouette};

/// Default inter-ocular angular half-split in degrees (`me = 15.46`).
pub const EYE_SPLIT_DEFAULT: f64 = 15.46;
/// Default eye capsule width in unit scale (`he = 0.186`).
pub const EYE_W_DEFAULT: f64 = 0.186;
/// Default eye capsule height in unit scale (`ge = 0.412`).
pub const EYE_H_DEFAULT: f64 = 0.412;
/// Horizon cull threshold (`depth <= 0.02` culls the eye).
pub const HORIZON_CULL_DEPTH: f64 = 0.02;
/// Horizon alpha fade ramp (`depth / 0.12`, so `depth == 0.06` yields `0.5`).
pub const HORIZON_FADE_DEPTH: f64 = 0.12;
/// Closed eyelid vertical squash floor (`0.06`).
pub const BLINK_CLOSED_SCALE: f64 = 0.06;
/// Worst-case organic wander yaw bound in degrees (`dt = 7.1`).
pub const WANDER_YAW_BOUND: f64 = 7.1;
/// Worst-case organic wander pitch bound in degrees (`ft = 5.5`).
pub const WANDER_PITCH_BOUND: f64 = 5.5;

/// 3D spherical head gaze angles in degrees (`yaw`, `pitch`, `roll`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GazeAngles {
    pub yaw: f64,
    pub pitch: f64,
    pub roll: f64,
}

impl Default for GazeAngles {
    fn default() -> Self {
        REST_GAZE
    }
}

/// Default rest gaze (`_e = { yaw: 28.49, pitch: 28.62, roll: -13.0 }`).
pub const REST_GAZE: GazeAngles = GazeAngles {
    yaw: 28.49,
    pitch: 28.62,
    roll: -13.0,
};

/// Orthonormal tangent-plane basis and Z depth of a projected eye on the unit sphere (`N`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectedEyeBasis {
    pub x: f64,
    pub y: f64,
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub depth: f64,
}

/// Single eye rest geometry (`w`, `h` in unit scale, `tilt` in degrees, `open` in `0..=1`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EyeSpec {
    pub w: f64,
    pub h: f64,
    pub tilt: f64,
    pub open: f64,
}

impl EyeSpec {
    #[inline]
    pub const fn new(w: f64, h: f64, tilt: f64, open: f64) -> Self {
        Self { w, h, tilt, open }
    }
}

/// Complete expression definition (`Se` entry in `BloubBot-RRilvzPQ.js:L219-L381`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExpressionDef {
    pub id: BloubExpression,
    pub gaze: GazeAngles,
    pub split: f64,
    pub eyes: [EyeSpec; 2],
}

/// Precomputed `(x, y)` face shift in unit scale keeping eyes inside non-circular silhouettes.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DecalageOffset {
    pub x: f64,
    pub y: f64,
}

/// Final rendered 2D affine eye capsule state in viewBox coordinates (`[-158, 158]`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ComposedEyeTransform {
    pub w: f64,
    pub h: f64,
    pub open: f64,
    pub rest_open: f64,
    pub open_squash: f64,
    pub alpha: f64,
    pub culled: bool,
    pub depth: f64,
    pub matrix: [f64; 6],
}

pub(crate) const fn sym_eyes(w: f64, h: f64, tilt: f64, open: f64) -> [EyeSpec; 2] {
    [
        EyeSpec::new(w, h, tilt, open),
        EyeSpec::new(w, h, -tilt, open),
    ]
}

/// Canonical 16 `EXPRESSIONS` table (`BloubBot-RRilvzPQ.js:L219-L381`).
pub const EXPRESSIONS: [ExpressionDef; 16] = [
    ExpressionDef {
        id: BloubExpression::Neutre,
        gaze: REST_GAZE,
        split: 15.46,
        eyes: sym_eyes(0.186, 0.412, 0.0, 1.0),
    },
    ExpressionDef {
        id: BloubExpression::Attentif,
        gaze: GazeAngles {
            yaw: 4.0,
            pitch: 5.0,
            roll: -4.0,
        },
        split: 16.0,
        eyes: sym_eyes(0.21, 0.44, 0.0, 1.0),
    },
    ExpressionDef {
        id: BloubExpression::Surpris,
        gaze: GazeAngles {
            yaw: 3.0,
            pitch: -3.0,
            roll: 0.0,
        },
        split: 19.0,
        eyes: sym_eyes(0.45, 0.47, 0.0, 1.0),
    },
    ExpressionDef {
        id: BloubExpression::Excite,
        gaze: GazeAngles {
            yaw: 6.0,
            pitch: -14.0,
            roll: 0.0,
        },
        split: 19.5,
        eyes: sym_eyes(0.4, 0.56, -10.0, 1.0),
    },
    ExpressionDef {
        id: BloubExpression::Heureux,
        gaze: GazeAngles {
            yaw: 5.0,
            pitch: 9.0,
            roll: 0.0,
        },
        split: 17.0,
        eyes: sym_eyes(0.27, 0.17, 14.0, 1.0),
    },
    ExpressionDef {
        id: BloubExpression::Hilare,
        gaze: GazeAngles {
            yaw: 4.0,
            pitch: 14.0,
            roll: 0.0,
        },
        split: 18.0,
        eyes: sym_eyes(0.34, 0.13, 20.0, 1.0),
    },
    ExpressionDef {
        id: BloubExpression::Colere,
        gaze: GazeAngles {
            yaw: 3.0,
            pitch: 7.0,
            roll: 0.0,
        },
        split: 17.0,
        eyes: sym_eyes(0.34, 0.15, 30.0, 1.0),
    },
    ExpressionDef {
        id: BloubExpression::Triste,
        gaze: GazeAngles {
            yaw: 3.0,
            pitch: -13.0,
            roll: 0.0,
        },
        split: 16.0,
        eyes: sym_eyes(0.22, 0.4, -28.0, 1.0),
    },
    ExpressionDef {
        id: BloubExpression::Effraye,
        gaze: GazeAngles {
            yaw: 2.0,
            pitch: -20.0,
            roll: 0.0,
        },
        split: 20.5,
        eyes: sym_eyes(0.4, 0.6, 0.0, 1.0),
    },
    ExpressionDef {
        id: BloubExpression::Mefiant,
        gaze: GazeAngles {
            yaw: 12.0,
            pitch: 6.0,
            roll: -6.0,
        },
        split: 16.0,
        eyes: [
            EyeSpec::new(0.21, 0.4, 0.0, 1.0),
            EyeSpec::new(0.22, 0.15, 0.0, 1.0),
        ],
    },
    ExpressionDef {
        id: BloubExpression::Confus,
        gaze: GazeAngles {
            yaw: -14.0,
            pitch: 3.0,
            roll: 8.0,
        },
        split: 16.5,
        eyes: [
            EyeSpec::new(0.2, 0.44, -18.0, 1.0),
            EyeSpec::new(0.28, 0.17, 14.0, 1.0),
        ],
    },
    ExpressionDef {
        id: BloubExpression::Curieux,
        gaze: GazeAngles {
            yaw: 16.0,
            pitch: -9.0,
            roll: -15.0,
        },
        split: 16.5,
        eyes: [
            EyeSpec::new(0.24, 0.46, -8.0, 1.0),
            EyeSpec::new(0.2, 0.38, -8.0, 1.0),
        ],
    },
    ExpressionDef {
        id: BloubExpression::Fier,
        gaze: GazeAngles {
            yaw: 5.0,
            pitch: 17.0,
            roll: 0.0,
        },
        split: 17.0,
        eyes: sym_eyes(0.3, 0.15, 18.0, 1.0),
    },
    ExpressionDef {
        id: BloubExpression::Timide,
        gaze: GazeAngles {
            yaw: -19.0,
            pitch: -14.0,
            roll: -7.0,
        },
        split: 14.0,
        eyes: sym_eyes(0.17, 0.3, 0.0, 1.0),
    },
    ExpressionDef {
        id: BloubExpression::Blase,
        gaze: GazeAngles {
            yaw: -22.0,
            pitch: 2.0,
            roll: 0.0,
        },
        split: 16.0,
        eyes: sym_eyes(0.3, 0.12, 0.0, 1.0),
    },
    ExpressionDef {
        id: BloubExpression::Somnolent,
        gaze: GazeAngles {
            yaw: 6.0,
            pitch: -9.0,
            roll: -3.0,
        },
        split: 16.0,
        eyes: sym_eyes(0.2, 0.42, 0.0, 0.42),
    },
];

#[inline]
pub(crate) const fn expression_index(expr: BloubExpression) -> usize {
    match expr {
        BloubExpression::Neutre => 0,
        BloubExpression::Attentif => 1,
        BloubExpression::Surpris => 2,
        BloubExpression::Excite => 3,
        BloubExpression::Heureux => 4,
        BloubExpression::Hilare => 5,
        BloubExpression::Colere => 6,
        BloubExpression::Triste => 7,
        BloubExpression::Effraye => 8,
        BloubExpression::Mefiant => 9,
        BloubExpression::Confus => 10,
        BloubExpression::Curieux => 11,
        BloubExpression::Fier => 12,
        BloubExpression::Timide => 13,
        BloubExpression::Blase => 14,
        BloubExpression::Somnolent => 15,
    }
}

/// Looks up the canonical `ExpressionDef` for `expr`.
#[inline]
pub fn expression_def(expr: BloubExpression) -> ExpressionDef {
    EXPRESSIONS[expression_index(expr)]
}

/// Linearly blends two expressions (`Ee(a, b, t)`), taking `id = b.id`.
pub fn blend_expression(a: &ExpressionDef, b: &ExpressionDef, t: f64) -> ExpressionDef {
    let lerp = |u: f64, v: f64| u + (v - u) * t;
    let blend_eye = |ea: EyeSpec, eb: EyeSpec| EyeSpec {
        w: lerp(ea.w, eb.w),
        h: lerp(ea.h, eb.h),
        tilt: lerp(ea.tilt, eb.tilt),
        open: lerp(ea.open, eb.open),
    };
    ExpressionDef {
        id: b.id,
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
    }
}

#[inline]
fn rotate_basis_pair(u: [f64; 3], v: [f64; 3], rad: f64) -> ([f64; 3], [f64; 3]) {
    let (s, c) = rad.sin_cos();
    (
        [
            u[0] * c + v[0] * s,
            u[1] * c + v[1] * s,
            u[2] * c + v[2] * s,
        ],
        [
            v[0] * c - u[0] * s,
            v[1] * c - u[1] * s,
            v[2] * c - u[2] * s,
        ],
    )
}

/// Exact 3D spherical eye projection (`N(gaze, scale, split)`): `Yaw -> Pitch -> Roll -> ±split`.
pub fn project_eyes_3d(gaze: GazeAngles, scale: f64, split: f64) -> [ProjectedEyeBasis; 2] {
    let mut r = [0.0, 0.0, 1.0];
    let mut i = [1.0, 0.0, 0.0];
    let mut a = [0.0, 1.0, 0.0];

    (r, i) = rotate_basis_pair(r, i, gaze.yaw.to_radians());
    (a, r) = rotate_basis_pair(a, r, gaze.pitch.to_radians());
    (i, a) = rotate_basis_pair(i, a, gaze.roll.to_radians());

    let project_side = |side: f64| -> ProjectedEyeBasis {
        let (o, s) = rotate_basis_pair(r, i, (split * side).to_radians());
        ProjectedEyeBasis {
            x: o[0] * scale,
            y: o[1] * scale,
            a: s[0],
            b: s[1],
            c: a[0],
            d: a[1],
            depth: o[2],
        }
    };

    [project_side(-1.0), project_side(1.0)]
}

/// Vertical eyelid squash curve (`I(open) = 0.06 + 0.94 * clamp01(open)`).
#[inline]
pub fn blink_scale(open: f64) -> f64 {
    BLINK_CLOSED_SCALE + (1.0 - BLINK_CLOSED_SCALE) * open.clamp(0.0, 1.0)
}

/// Evaluates horizon culling (`depth <= 0.02`) and smooth alpha fade (`depth / 0.12`).
#[inline]
pub fn horizon_eye_visibility(depth: f64, eye_alpha: f64) -> (bool, f64) {
    if eye_alpha <= 0.01 || depth <= HORIZON_CULL_DEPTH {
        (true, 0.0)
    } else {
        (
            false,
            eye_alpha * (depth / HORIZON_FADE_DEPTH).clamp(0.0, 1.0),
        )
    }
}

/// Composes final 2D affine eye capsule transforms (`BloubBot-RRilvzPQ.js:L1750-L1766`).
#[allow(clippy::too_many_arguments)]
pub fn compose_eye_transforms(
    sil: &Silhouette,
    gaze: GazeAngles,
    split: f64,
    eyes: &[EyeSpec; 2],
    eye_alpha: f64,
    effective_lid: f64,
    off_x_total: f64,
    off_y_total: f64,
    decalage: DecalageOffset,
    scale: f64,
    eye_scale: f64,
) -> [ComposedEyeTransform; 2] {
    let basis = project_eyes_3d(gaze, scale, split);
    let safe_eye_scale = if eye_scale.is_finite() && eye_scale > 0.0 {
        eye_scale
    } else {
        1.0
    };

    std::array::from_fn(|idx| {
        let r = basis[idx];
        let spec = eyes[idx];
        let rest_open = blink_scale(spec.open);
        let open_squash = blink_scale(effective_lid.min(spec.open));
        let (culled, alpha) = horizon_eye_visibility(r.depth, eye_alpha);

        let radial = radius_at_angle(&sil.radii, r.y.atan2(r.x) - sil.rot);
        let (ls, lc) = spec.tilt.to_radians().sin_cos();
        let m_a = r.a * lc + r.c * ls;
        let m_b = (r.b * lc + r.d * ls) * open_squash;
        let m_c = -r.a * ls + r.c * lc;
        let m_d = (-r.b * ls + r.d * lc) * open_squash;
        let tx = r.x * radial + (off_x_total + decalage.x) * scale;
        let ty = r.y * radial + (off_y_total + decalage.y) * scale;

        ComposedEyeTransform {
            w: (spec.w * safe_eye_scale * scale).max(0.01),
            h: (spec.h * safe_eye_scale * scale).max(0.01),
            open: spec.open,
            rest_open,
            open_squash,
            alpha,
            culled,
            depth: r.depth,
            matrix: [m_a, m_b, m_c, m_d, tx, ty],
        }
    })
}

/// Local eye capsule SVG path `Ie(W, H)` where `W` and `H` are in viewBox units (`eye.w`, `eye.h`).
pub fn eye_capsule_svg_path(w: f64, h: f64) -> String {
    let hw = w.max(0.01) * 0.5;
    let hh = h.max(0.01) * 0.5;
    let cr = hw.min(hh);
    let t = fmt_svg_num;
    format!(
        "M{} {}A{} {} 0 0 1 {} {}L{} {}A{} {} 0 0 1 {} {}L{} {}A{} {} 0 0 1 {} {}L{} {}A{} {} 0 0 1 {} {}Z",
        t(-hw),
        t(-hh + cr),
        t(cr),
        t(cr),
        t(-hw + cr),
        t(-hh),
        t(hw - cr),
        t(-hh),
        t(cr),
        t(cr),
        t(hw),
        t(-hh + cr),
        t(hw),
        t(hh - cr),
        t(cr),
        t(cr),
        t(hw - cr),
        t(hh),
        t(-hw + cr),
        t(hh),
        t(cr),
        t(cr),
        t(-hw),
        t(hh - cr),
    )
}

/// Formats a 6-element affine matrix as SVG `matrix(a,b,c,d,tx,ty)`.
pub fn eye_matrix_svg_attr(matrix: &[f64; 6]) -> String {
    let t = fmt_svg_num;
    format!(
        "matrix({},{},{},{},{},{})",
        t(matrix[0]),
        t(matrix[1]),
        t(matrix[2]),
        t(matrix[3]),
        t(matrix[4]),
        t(matrix[5]),
    )
}

