//! 1:1 64-ray polar silhouettes, measured profiles, and closed Catmull-Rom Bezier paths
//! for `@norbert_bodziony/bloub@0.7.0` (`BloubBot-RRilvzPQ.js:L21, L401-L893, L982-L1005`).

use std::f64::consts::{PI, TAU};
use std::sync::LazyLock;

use gpui::{point, px, Path, PathBuilder, Pixels, Point};
use openbot_contracts::{BloubShape, EngineShapeId};

/// Canonical radial unit scale (`scale = 100.0`).
pub const RAYON: f64 = 100.0;
/// Half viewBox extent (`158.0`, spanning `-158..158`).
pub const DEMI_VIEWBOX: f64 = 158.0;
/// Full viewBox extent (`316.0`).
pub const VIEW_BOX: f64 = 316.0;
/// Canonical SVG `viewBox` attribute string.
pub const VIEW_BOX_STR: &str = "-158 -158 316 316";
/// Default eye/backing paper hex color.
pub const DEFAULT_PAPER: &str = "#f9f9f9";
/// Canonical `notify` badge accent blue.
pub const NOTIF_BLUE: &str = "#2496e8";
/// Polar sample count around `[0, 2*PI)`.
pub const SILHOUETTE_RAYS: usize = 64;

/// Exclamation bar vertical center offset (`$e = -0.1875`).
pub const EXCLAIM_CY: f64 = -0.1875;
/// Play-state triangle centroid offset (`at = 0.213`).
pub const PLAY_TRIANGLE_OFFSET: f64 = 0.213;
/// Thinking-state three-dot X offsets (`O`).
pub const DOT_X: [f64; 3] = [-0.557, -0.013, 0.532];
/// Thinking-state dot base radius (`k = 0.165`).
pub const DOT_R: f64 = 0.165;
/// Thinking-state dot pulse peak factor (`ie = 1.25`).
pub const DOT_PEAK: f64 = 1.25;
/// Comet-state contracted dot radius (`ue = 0.129`).
pub const COMET_DOT: f64 = 0.129;

/// Verbatim 64-ray measured egg profile (`profiles.ts`).
pub const PROFILE_EGG: [f64; 64] = [
    0.8369, 0.8424, 0.8497, 0.8585, 0.8674, 0.8775, 0.8878, 0.8983, 0.9089, 0.9185, 0.9288, 0.9374,
    0.9445, 0.9504, 0.9543, 0.9559, 0.9555, 0.9519, 0.9466, 0.9389, 0.9302, 0.9193, 0.9085, 0.8969,
    0.8852, 0.8734, 0.8625, 0.8513, 0.8411, 0.8325, 0.8243, 0.8179, 0.8137, 0.8112, 0.8102, 0.8128,
    0.8178, 0.8262, 0.8374, 0.8518, 0.8702, 0.8922, 0.9169, 0.9446, 0.9741, 1.0023, 1.0267, 1.0433,
    1.0481, 1.0393, 1.0216, 0.997, 0.9697, 0.9418, 0.9169, 0.8949, 0.876, 0.8604, 0.849, 0.8394,
    0.8337, 0.8314, 0.8305, 0.8326,
];

/// Verbatim 64-ray measured hexagon state profile (`profiles.ts`).
pub const PROFILE_HEXAGON: [f64; 64] = [
    0.921, 0.9282, 0.9441, 0.9706, 0.9984, 1.0059, 0.9896, 0.9562, 0.929, 0.9124, 0.9047, 0.9058,
    0.9157, 0.9349, 0.9642, 0.9873, 0.9882, 0.9665, 0.9336, 0.9105, 0.8968, 0.8918, 0.8955, 0.908,
    0.9293, 0.9611, 0.982, 0.9812, 0.959, 0.9282, 0.9089, 0.8978, 0.8964, 0.9026, 0.9189, 0.9439,
    0.9778, 0.999, 0.9964, 0.9713, 0.9439, 0.9274, 0.9196, 0.9206, 0.9308, 0.9502, 0.9799, 1.0121,
    1.0226, 1.0071, 0.9752, 0.951, 0.9366, 0.9316, 0.9351, 0.9485, 0.9711, 1.0026, 1.0213, 1.0155,
    0.9863, 0.9547, 0.9347, 0.9232,
];

/// Verbatim 64-ray measured play/orbit triangle state profile (`profiles.ts`).
pub const PROFILE_TRIANGLE: [f64; 64] = [
    0.7819, 0.8211, 0.8747, 0.944, 1.0223, 1.096, 1.1401, 1.134, 1.0808, 1.0047, 0.9265, 0.8603,
    0.8104, 0.773, 0.745, 0.7273, 0.7151, 0.7118, 0.7148, 0.7245, 0.7427, 0.768, 0.8037, 0.8518,
    0.9148, 0.9876, 1.0583, 1.1073, 1.1109, 1.0667, 0.994, 0.9164, 0.8482, 0.7948, 0.7555, 0.7261,
    0.7056, 0.6925, 0.6859, 0.6869, 0.6938, 0.7084, 0.7305, 0.7615, 0.804, 0.8595, 0.9311, 1.0092,
    1.0791, 1.1171, 1.1054, 1.0501, 0.9779, 0.905, 0.845, 0.799, 0.7656, 0.7413, 0.7258, 0.716,
    0.7146, 0.7204, 0.733, 0.7528,
];

struct PolarBasis {
    cos: [f64; 64],
    sin: [f64; 64],
}

static POLAR_BASIS: LazyLock<PolarBasis> = LazyLock::new(|| {
    let mut cos = [0.0; 64];
    let mut sin = [0.0; 64];
    for i in 0..64 {
        let theta = (TAU * (i as f64)) / 64.0;
        cos[i] = theta.cos();
        sin[i] = theta.sin();
    }
    PolarBasis { cos, sin }
});

/// Exclamation state bar 64-ray radii (`et`).
pub static EXCLAIM_BAR_RADII: LazyLock<[f64; 64]> = LazyLock::new(|| {
    let stadium = tangent_stadium(0.0, -0.505, 0.132, 0.0, 0.13, 0.075, 96);
    ray_polygon(&stadium, 0.0, EXCLAIM_CY)
});

/// Alert state bar 64-ray radii (`tt`).
pub static ALERT_BAR_RADII: LazyLock<[f64; 64]> = LazyLock::new(|| {
    let stadium = tangent_stadium(0.0, -0.2535, 0.1345, 0.0, 0.2535, 0.1345, 96);
    ray_polygon(&stadium, 0.0, 0.0)
});

/// Alert state teardrop dot SVG path at unit scale (`it`).
pub static ALERT_DROP_PATH: LazyLock<String> =
    LazyLock::new(|| polygon_svg_path(&alert_drop_points(), 1.0));

/// 64-ray polar silhouette with 2D rigid/anisotropic pose parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct Silhouette {
    pub radii: [f64; 64],
    pub rot: f64,
    pub cx: f64,
    pub cy: f64,
    pub sx: f64,
    pub sy: f64,
}

impl Default for Silhouette {
    fn default() -> Self {
        Self {
            radii: [1.0; 64],
            rot: 0.0,
            cx: 0.0,
            cy: 0.0,
            sx: 1.0,
            sy: 1.0,
        }
    }
}

impl Silhouette {
    #[inline]
    pub fn circle(radius: f64) -> Self {
        Self {
            radii: [radius; 64],
            ..Self::default()
        }
    }

    #[inline]
    pub fn from_radii(radii: [f64; 64]) -> Self {
        Self {
            radii,
            ..Self::default()
        }
    }
}

/// Exact ECMAScript `Math.round(x * 100) / 100` (`T(x)`), normalizing `-0.0` to `0.0`.
#[inline]
pub fn js_round2(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    let scaled = x * 100.0;
    let fl = scaled.floor();
    let rounded = if scaled - fl >= 0.5 { fl + 1.0 } else { fl };
    let out = rounded / 100.0;
    if out == 0.0 {
        0.0
    } else {
        out
    }
}

/// Formats `x` with `js_round2` matching JS `Number.prototype.toString()` (no trailing `.0`).
#[inline]
pub fn fmt_svg_num(x: f64) -> String {
    format!("{}", js_round2(x))
}

/// Wraps an angle in radians into `[-PI, PI]`.
#[inline]
pub fn wrap_pi(mut angle: f64) -> f64 {
    while angle > PI {
        angle -= TAU;
    }
    while angle < -PI {
        angle += TAU;
    }
    angle
}

/// Scales `radii` so its maximum element equals `target_max` (`q(radii, target_max)`).
pub fn normalize_radii(mut radii: [f64; 64], target_max: f64) -> [f64; 64] {
    let max_r = radii.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if max_r <= 0.0 || !max_r.is_finite() {
        return radii;
    }
    let scale = target_max / max_r;
    for r in &mut radii {
        *r *= scale;
    }
    radii
}

/// Ray-polygon intersection from `(ox, oy)` across all 64 polar directions (`W(poly, ox, oy)`).
pub fn ray_polygon(poly: &[(f64, f64)], ox: f64, oy: f64) -> [f64; 64] {
    let mut out = [0.0; 64];
    let m = poly.len();
    if m < 2 {
        return out;
    }
    let basis = &*POLAR_BASIS;
    for a in 0..64 {
        let bx = basis.cos[a];
        let vy = basis.sin[a];
        let mut best = 0.0;
        for j in 0..m {
            let (px, py) = poly[j];
            let (nx, ny) = poly[(j + 1) % m];
            let dx = nx - px;
            let dy = ny - py;
            let det = bx * dy - vy * dx;
            if det.abs() < 1e-9 {
                continue;
            }
            let qx = px - ox;
            let qy = py - oy;
            let h = (qx * dy - qy * dx) / det;
            let g = (qx * vy - qy * bx) / det;
            if h > best && (0.0..=1.0).contains(&g) {
                best = h;
            }
        }
        out[a] = best;
    }
    out
}

/// Tangent stadium / cone-capsule polygon between `(x1, y1, r1)` and `(x2, y2, r2)` (`G`).
pub fn tangent_stadium(
    x1: f64,
    y1: f64,
    r1: f64,
    x2: f64,
    y2: f64,
    r2: f64,
    steps: usize,
) -> Vec<(f64, f64)> {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let raw_l = dx.hypot(dy);
    let l = if raw_l == 0.0 { 1e-6 } else { raw_l };
    let u = dy.atan2(dx);
    let d = ((r1 - r2) / l).clamp(-1.0, 1.0).acos();
    let half = (steps / 2).max(1);
    let mut pts = Vec::with_capacity((half + 1) * 2);
    for k in 0..=half {
        let frac = (k as f64) / (half as f64);
        let alpha = u + d + (TAU - 2.0 * d) * frac;
        pts.push((x1 + r1 * alpha.cos(), y1 + r1 * alpha.sin()));
    }
    for k in 0..=half {
        let frac = (k as f64) / (half as f64);
        let alpha = u - d + (2.0 * d) * frac;
        pts.push((x2 + r2 * alpha.cos(), y2 + r2 * alpha.sin()));
    }
    pts
}

/// Superellipse polar profile (`Me(exp, rx, ry)`).
pub fn superellipse_radii(exp: f64, rx: f64, ry: f64) -> [f64; 64] {
    let basis = &*POLAR_BASIS;
    let mut out = [0.0; 64];
    for i in 0..64 {
        let term = (basis.cos[i] / rx).abs().powf(exp) + (basis.sin[i] / ry).abs().powf(exp);
        out[i] = term.powf(-1.0 / exp);
    }
    out
}

/// Ray-circle union from origin across `(cx, cy, r)` circles (`K`).
pub fn ray_circle_union(circles: &[(f64, f64, f64)]) -> [f64; 64] {
    let basis = &*POLAR_BASIS;
    let mut out = [0.0; 64];
    for a in 0..64 {
        let bx = basis.cos[a];
        let vy = basis.sin[a];
        let mut best = 0.0;
        for &(cx, cy, cr) in circles {
            let e = bx * cx + vy * cy;
            let disc = e * e - (cx * cx + cy * cy - cr * cr);
            if disc >= 0.0 {
                let cand = e + disc.sqrt();
                if cand > best {
                    best = cand;
                }
            }
        }
        out[a] = best;
    }
    out
}

/// Rounded polygon ray-cast from inner corner centers (`Ne`).
pub fn rounded_polygon_radii(verts: &[(f64, f64)], corner_r: f64, arc_steps: usize) -> [f64; 64] {
    let n = verts.len();
    if n < 3 {
        return [0.0; 64];
    }
    let steps = arc_steps.max(1);
    let edge_normal_angle = |(ax, ay): (f64, f64), (bx, by): (f64, f64)| -> f64 {
        let dx = bx - ax;
        let dy = by - ay;
        let len = {
            let h = dx.hypot(dy);
            if h == 0.0 {
                1.0
            } else {
                h
            }
        };
        (-dx / len).atan2(dy / len)
    };
    let mut pts = Vec::with_capacity(n * (steps + 1));
    for o in 0..n {
        let prev = verts[(o + n - 1) % n];
        let cur = verts[o];
        let next = verts[(o + 1) % n];
        let u_prev = edge_normal_angle(prev, cur);
        let u_next = edge_normal_angle(cur, next);
        let du = wrap_pi(u_next - u_prev);
        for s in 0..=steps {
            let alpha = u_prev + du * ((s as f64) / (steps as f64));
            pts.push((
                cur.0 + corner_r * alpha.cos(),
                cur.1 + corner_r * alpha.sin(),
            ));
        }
    }
    ray_polygon(&pts, 0.0, 0.0)
}

/// Regular `n`-gon with rounded corners (`Pe(n, R, corner_r, rot_deg)`).
pub fn regular_rounded_polygon_radii(
    n: usize,
    radius: f64,
    corner_r: f64,
    rot_deg: f64,
) -> [f64; 64] {
    let rot_rad = rot_deg.to_radians();
    let inner = radius - corner_r;
    let verts: Vec<(f64, f64)> = (0..n)
        .map(|k| {
            let a = rot_rad + (TAU * (k as f64)) / (n as f64);
            (inner * a.cos(), inner * a.sin())
        })
        .collect();
    rounded_polygon_radii(&verts, corner_r, 10)
}

/// Per-ray maximum across multiple 64-ray profiles (`Be`).
pub fn union_radii(slices: &[[f64; 64]]) -> [f64; 64] {
    let mut out = [0.0; 64];
    for slice in slices {
        for i in 0..64 {
            if slice[i] > out[i] {
                out[i] = slice[i];
            }
        }
    }
    out
}

/// Axis-aligned rectangle ray profile (`Ve(x1, y1, x2, y2)`).
pub fn rect_radii(x1: f64, y1: f64, x2: f64, y2: f64) -> [f64; 64] {
    ray_polygon(&[(x1, y1), (x2, y1), (x2, y2), (x1, y2)], 0.0, 0.0)
}

/// Arch of `count` circles for `fantome` / `meduse` / `poulpe` (`He`).
pub fn arch_circles(
    count: usize,
    half_span: f64,
    y0: f64,
    r: f64,
    arch: f64,
) -> Vec<(f64, f64, f64)> {
    if count <= 1 {
        return vec![(0.0, y0, r)];
    }
    (0..count)
        .map(|o| {
            let s = ((o as f64) / ((count - 1) as f64)) * 2.0 - 1.0;
            (s * half_span, y0 - arch * s * s, r)
        })
        .collect()
}

/// Closed linear polygon SVG path (`Fe(pts, scale)` -> `M...L...Z`).
pub fn polygon_svg_path(pts: &[(f64, f64)], scale: f64) -> String {
    let Some(&(x0, y0)) = pts.first() else {
        return String::new();
    };
    let mut out = format!("M{} {}", fmt_svg_num(x0 * scale), fmt_svg_num(y0 * scale));
    for &(x, y) in &pts[1..] {
        out.push('L');
        out.push_str(&fmt_svg_num(x * scale));
        out.push(' ');
        out.push_str(&fmt_svg_num(y * scale));
    }
    out.push('Z');
    out
}

/// Returns the 98-point tangent cone-capsule polygon for the `alert` drop dot at unit scale.
pub fn alert_drop_points() -> Vec<(f64, f64)> {
    tangent_stadium(0.0, 0.0, 0.118, 0.0, 0.172, 0.012, 96)
}

/// Exclamation bar silhouette (`nt()`).
pub fn exclaim_bar_silhouette() -> Silhouette {
    Silhouette {
        radii: *EXCLAIM_BAR_RADII,
        cy: EXCLAIM_CY,
        ..Silhouette::default()
    }
}

/// Alert bar silhouette (`rt(overrides)`).
pub fn alert_bar_silhouette(rot: f64, cx: f64, cy: f64) -> Silhouette {
    Silhouette {
        radii: *ALERT_BAR_RADII,
        rot,
        cx,
        cy,
        sx: 1.0,
        sy: 1.0,
    }
}

/// Play/Orbit rounded triangle state silhouette (`ot(rot)`).
pub fn play_triangle_silhouette(rot: f64) -> Silhouette {
    Silhouette {
        radii: PROFILE_TRIANGLE,
        rot,
        cx: -PLAY_TRIANGLE_OFFSET * rot.sin(),
        cy: PLAY_TRIANGLE_OFFSET * rot.cos(),
        sx: 1.0,
        sy: 1.0,
    }
}

/// Original Flower & Fruit 64-ray silhouette: 太阳花 (Sunny Daisy) (wire slot `cercle`).
pub const PROFILE_ORIGINAL_SUNNY_DAISY: [f64; 64] = [
    1.0356, 1.0339, 0.999, 0.9567, 0.9266, 0.9567, 0.999, 1.0339,
    1.0356, 1.0339, 0.999, 0.9567, 0.9266, 0.9567, 0.999, 1.0339,
    1.0356, 1.0339, 0.999, 0.9567, 0.9266, 0.9567, 0.999, 1.0339,
    1.0356, 1.0339, 0.999, 0.9567, 0.9266, 0.9567, 0.999, 1.0339,
    1.0356, 1.0339, 0.999, 0.9567, 0.9266, 0.9567, 0.999, 1.0339,
    1.0356, 1.0339, 0.999, 0.9567, 0.9266, 0.9567, 0.999, 1.0339,
    1.0356, 1.0339, 0.999, 0.9567, 0.9266, 0.9567, 0.999, 1.0339,
    1.0356, 1.0339, 0.999, 0.9567, 0.9266, 0.9567, 0.999, 1.0339,
];

/// Original Flower & Fruit 64-ray silhouette: 小柠檬 (Sunny Lemon) (wire slot `galet`).
pub const PROFILE_ORIGINAL_SUNNY_LEMON: [f64; 64] = [
    1.1371, 1.1139, 1.0637, 0.9909, 0.9184, 0.8744, 0.8623, 0.8403,
    0.8232, 0.8362, 0.8479, 0.8378, 0.8239, 0.8258, 0.8156, 0.8023,
    0.7994, 0.7969, 0.7909, 0.7945, 0.8118, 0.8151, 0.8246, 0.858,
    0.8757, 0.8842, 0.896, 0.9141, 0.9428, 1.0077, 1.0899, 1.1331,
    1.1508, 1.1419, 1.0925, 1.0123, 0.929, 0.8956, 0.8949, 0.895,
    0.8781, 0.8694, 0.8588, 0.8478, 0.8435, 0.8396, 0.8316, 0.8274,
    0.8325, 0.8335, 0.8325, 0.8399, 0.8462, 0.8527, 0.8565, 0.8654,
    0.8764, 0.8839, 0.8952, 0.9051, 0.9367, 1.0045, 1.0869, 1.1285,
];

/// Original Flower & Fruit 64-ray silhouette: 樱花 (Cherry Blossom) (wire slot `squircle`).
pub const PROFILE_ORIGINAL_CHERRY_BLOSSOM: [f64; 64] = [
    0.9585, 0.9531, 0.9128, 0.858, 0.8423, 0.865, 0.9013, 0.9357,
    0.9645, 1.015, 1.0467, 1.0313, 1.012, 0.9905, 0.9515, 0.9152,
    0.9286, 0.958, 0.9803, 0.978, 0.9879, 1.0152, 1.0394, 1.0539,
    1.0429, 1.009, 0.9652, 0.915, 0.8943, 0.9162, 0.9361, 0.9492,
    0.975, 0.9905, 0.9957, 1.0013, 0.9923, 0.9745, 0.9542, 0.9233,
    0.8862, 0.8576, 0.861, 0.8947, 0.9379, 0.9704, 0.9852, 0.9946,
    0.9987, 0.9951, 0.977, 0.9512, 0.9103, 0.8613, 0.8365, 0.8517,
    0.8864, 0.9275, 0.9494, 0.9627, 0.9833, 0.9868, 0.978, 0.9625,
];

/// Original Flower & Fruit 64-ray silhouette: 甜柿 (Sweet Persimmon) (wire slot `capsule`).
pub const PROFILE_ORIGINAL_SWEET_PERSIMMON: [f64; 64] = [
    1.0063, 1.0201, 1.0307, 1.0198, 1.0158, 0.9968, 0.9804, 0.9712,
    0.9705, 0.9763, 0.9745, 0.967, 0.9564, 0.9594, 0.9525, 0.9148,
    0.9064, 0.9008, 0.8944, 0.9076, 0.9364, 0.9547, 0.9824, 1.011,
    1.0203, 1.0368, 1.0403, 1.0446, 1.0508, 1.0244, 1.0075, 1.012,
    0.9981, 0.9611, 0.9315, 0.9058, 0.8829, 0.8464, 0.8172, 0.818,
    0.852, 0.8769, 0.8764, 0.8646, 0.8462, 0.8461, 0.8808, 0.92,
    0.9486, 0.932, 0.8825, 0.8466, 0.8516, 0.8792, 0.8949, 0.9037,
    0.8893, 0.8548, 0.842, 0.8641, 0.8934, 0.9225, 0.9597, 0.9845,
];

/// Original Flower & Fruit 64-ray silhouette: 水蜜桃 (Sweet Peach) (wire slot `triangle`).
pub const PROFILE_ORIGINAL_SWEET_PEACH: [f64; 64] = [
    0.9914, 1.007, 1.0158, 1.0159, 1.0107, 1.0134, 1.0138, 1.0156,
    1.0165, 1.0268, 1.0509, 1.0558, 1.0263, 0.9969, 0.9738, 0.9639,
    0.967, 0.9589, 0.9602, 0.9792, 0.9853, 0.9959, 1.0079, 1.0428,
    1.0518, 1.0516, 1.0714, 1.0667, 1.0575, 1.0451, 1.0282, 1.0133,
    0.9979, 0.9676, 0.9383, 0.9171, 0.9006, 0.8883, 0.8673, 0.8434,
    0.8323, 0.8287, 0.8181, 0.8178, 0.8472, 0.8894, 0.9336, 0.9685,
    0.986, 0.9731, 0.9403, 0.8908, 0.8507, 0.8323, 0.8224, 0.8231,
    0.8346, 0.8522, 0.8705, 0.8855, 0.902, 0.9221, 0.9466, 0.9727,
];

/// Original Flower & Fruit 64-ray silhouette: 苹果 (Crisp Apple) (wire slot `hexagone`).
pub const PROFILE_ORIGINAL_CRISP_APPLE: [f64; 64] = [
    0.998, 0.9988, 0.9874, 0.9832, 0.9679, 0.9517, 0.9592, 0.9675,
    0.9818, 1.0036, 1.0381, 1.0495, 1.0316, 1.0149, 1.0003, 0.99,
    0.9889, 0.9863, 0.9825, 0.9854, 0.9972, 1.0063, 1.0363, 1.0509,
    1.0535, 1.0545, 1.0255, 1.0207, 1.0293, 1.0251, 1.0166, 1.0258,
    1.0117, 0.9932, 0.9875, 0.9809, 0.9642, 0.9427, 0.9171, 0.8934,
    0.8627, 0.8232, 0.7826, 0.7466, 0.7063, 0.68, 0.6962, 0.8031,
    0.9474, 1.0057, 0.9504, 0.8114, 0.731, 0.7436, 0.782, 0.8186,
    0.8588, 0.8923, 0.9085, 0.9322, 0.9518, 0.9654, 0.9738, 0.9854,
];

/// Original Flower & Fruit 64-ray silhouette: 四叶花 (Clover Bloom) (wire slot `nuage`).
pub const PROFILE_ORIGINAL_CLOVER_BLOOM: [f64; 64] = [
    0.808, 0.8269, 0.8621, 0.8829, 0.9085, 0.9344, 0.9633, 0.9825,
    0.9949, 1.0121, 1.0046, 0.9873, 0.9579, 0.9099, 0.8598, 0.819,
    0.8288, 0.8461, 0.8776, 0.913, 0.9438, 0.9755, 0.9965, 1.0223,
    1.0155, 1.0043, 0.9887, 0.984, 0.9486, 0.9013, 0.8534, 0.8004,
    0.7837, 0.8028, 0.8397, 0.8932, 0.9329, 0.9507, 0.9683, 0.9912,
    1.0093, 1.0156, 1.0136, 0.9962, 0.9763, 0.9531, 0.9027, 0.8453,
    0.815, 0.8306, 0.8785, 0.9304, 0.9713, 1.0035, 1.0278, 1.0349,
    1.0275, 1.0175, 1.0033, 0.98, 0.9468, 0.9013, 0.853, 0.8199,
];

/// Original Flower & Fruit 64-ray silhouette: 无花果 (Sweet Fig) (wire slot `goutte`).
pub const PROFILE_ORIGINAL_SWEET_FIG: [f64; 64] = [
    0.7732, 0.7895, 0.806, 0.8249, 0.8286, 0.8396, 0.8547, 0.8752,
    0.9138, 0.9608, 0.998, 1.0308, 1.048, 1.0637, 1.0584, 1.044,
    1.0364, 1.0235, 0.9973, 1.0, 0.9932, 0.974, 0.9643, 0.9643,
    0.942, 0.9108, 0.892, 0.8713, 0.847, 0.8162, 0.796, 0.7709,
    0.7317, 0.6977, 0.6717, 0.6552, 0.6343, 0.6247, 0.6204, 0.6062,
    0.5954, 0.5982, 0.6085, 0.637, 0.7055, 0.8242, 0.958, 1.0363,
    1.063, 1.0583, 0.9996, 0.886, 0.7659, 0.6799, 0.6421, 0.6259,
    0.6199, 0.6271, 0.6354, 0.6501, 0.6681, 0.6961, 0.7166, 0.7387,
];

/// Original Flower & Fruit 64-ray silhouette: 小草莓 (Sweet Berry) (wire slot `carre`).
pub const PROFILE_ORIGINAL_SWEET_BERRY: [f64; 64] = [
    0.9459, 0.9576, 0.944, 0.9148, 0.9034, 0.8658, 0.8288, 0.8131,
    0.8107, 0.8186, 0.8344, 0.8833, 0.9365, 0.9741, 0.9888, 1.0087,
    1.0165, 0.978, 0.9452, 0.9198, 0.9006, 0.8861, 0.8624, 0.8444,
    0.8423, 0.8632, 0.8876, 0.9009, 0.9102, 0.924, 0.9328, 0.9421,
    0.9456, 0.944, 0.9241, 0.9094, 0.8997, 0.905, 0.9203, 0.9286,
    0.9217, 0.9084, 0.8883, 0.8631, 0.8445, 0.8351, 0.8897, 0.9866,
    1.021, 0.9783, 0.8843, 0.8206, 0.8277, 0.8595, 0.8936, 0.9144,
    0.9244, 0.93, 0.9207, 0.9141, 0.913, 0.9099, 0.916, 0.9264,
];

/// Original Flower & Fruit 64-ray silhouette: 莲花 (Lotus Bloom) (wire slot `losange`).
pub const PROFILE_ORIGINAL_LOTUS_BLOOM: [f64; 64] = [
    0.9368, 0.9497, 0.9656, 0.9781, 0.9896, 0.9863, 0.9867, 1.0,
    0.988, 0.9587, 0.9379, 0.9335, 0.9586, 1.0077, 1.0429, 1.0377,
    1.0023, 0.9717, 0.9475, 0.9184, 0.9047, 0.9173, 0.9409, 0.966,
    0.9851, 0.9924, 1.0221, 1.0476, 1.048, 1.0026, 0.9401, 0.893,
    0.877, 0.8976, 0.9302, 0.9559, 0.9841, 0.9981, 0.9966, 0.9947,
    0.9775, 0.9471, 0.9123, 0.8916, 0.9115, 0.9589, 1.0045, 1.0303,
    1.0343, 1.0303, 1.009, 0.9782, 0.9379, 0.9105, 0.9365, 0.9773,
    0.9987, 1.0129, 1.0259, 1.031, 1.0108, 0.9813, 0.9544, 0.9313,
];

/// Original Flower & Fruit 64-ray silhouette: 郁金香 (Tulip Bloom) (wire slot `pentagone`).
pub const PROFILE_ORIGINAL_TULIP_BLOOM: [f64; 64] = [
    0.9375, 0.9379, 0.9383, 0.944, 0.9283, 0.9132, 0.9172, 0.9412,
    0.9548, 0.9652, 0.9858, 0.9846, 0.9698, 0.9717, 0.9729, 0.9671,
    0.9668, 0.9438, 0.9318, 0.9576, 0.9777, 0.9836, 0.9939, 1.0054,
    1.0069, 1.012, 1.0063, 0.9844, 0.975, 0.9635, 0.9453, 0.9177,
    0.9008, 0.8994, 0.9005, 0.8866, 0.8803, 0.8796, 0.891, 0.9108,
    0.9138, 0.9198, 0.9306, 0.9217, 0.8822, 0.8528, 0.8927, 0.9521,
    0.9887, 0.9724, 0.8907, 0.8438, 0.8885, 0.924, 0.9269, 0.923,
    0.9194, 0.9096, 0.8938, 0.8816, 0.8803, 0.8804, 0.8806, 0.9096,
];

/// Original Flower & Fruit 64-ray silhouette: 甜雪梨 (Cozy Pear) (wire slot `fantome`).
pub const PROFILE_ORIGINAL_COZY_PEAR: [f64; 64] = [
    0.7814, 0.7987, 0.8123, 0.8404, 0.8563, 0.8595, 0.8741, 0.9068,
    0.957, 1.0231, 1.0602, 1.0776, 1.0933, 1.101, 1.091, 1.0838,
    1.07, 1.0476, 1.03, 1.0234, 1.0066, 0.9819, 0.9744, 0.9561,
    0.942, 0.9303, 0.9157, 0.8866, 0.8454, 0.8276, 0.801, 0.757,
    0.7234, 0.7077, 0.6875, 0.66, 0.6587, 0.6501, 0.6388, 0.6496,
    0.6728, 0.6919, 0.717, 0.7516, 0.7836, 0.8144, 0.8525, 0.9138,
    1.0293, 1.0968, 1.0456, 0.9208, 0.8345, 0.7964, 0.7735, 0.7498,
    0.7225, 0.7045, 0.6933, 0.6871, 0.6944, 0.7161, 0.74, 0.7565,
];

/// Original Flower & Fruit 64-ray silhouette: 风铃花 (Bellflower) (wire slot `meduse`).
pub const PROFILE_ORIGINAL_BELLFLOWER: [f64; 64] = [
    0.9926, 1.0, 1.0226, 1.0628, 1.0875, 1.0837, 1.077, 1.072,
    1.031, 0.9658, 0.8917, 0.8367, 0.8291, 0.8352, 0.8481, 0.8553,
    0.8411, 0.8239, 0.7909, 0.7522, 0.7521, 0.7915, 0.8414, 0.941,
    1.0323, 1.0914, 1.1147, 1.1113, 1.107, 1.0627, 1.0039, 0.9644,
    0.9365, 0.9196, 0.9091, 0.9045, 0.9002, 0.8855, 0.8732, 0.868,
    0.8581, 0.8565, 0.8615, 0.8685, 0.8645, 0.8572, 0.8624, 0.8777,
    0.8772, 0.879, 0.8748, 0.8716, 0.8706, 0.8771, 0.886, 0.892,
    0.8944, 0.9019, 0.9019, 0.9132, 0.9251, 0.9306, 0.9447, 0.9717,
];

/// Original Flower & Fruit 64-ray silhouette: 小石榴 (Pomegranate) (wire slot `poulpe`).
pub const PROFILE_ORIGINAL_POMEGRANATE: [f64; 64] = [
    0.9095, 0.9237, 0.9283, 0.9306, 0.9361, 0.942, 0.949, 0.9742,
    1.0102, 1.0416, 1.0642, 1.0654, 1.0689, 1.0773, 1.0783, 1.0572,
    1.0388, 1.0354, 1.0263, 1.0286, 1.039, 1.0373, 1.0407, 1.0533,
    1.0605, 1.0393, 1.0063, 1.0027, 0.9836, 0.9518, 0.9315, 0.9155,
    0.8945, 0.8652, 0.8425, 0.8239, 0.795, 0.7724, 0.7566, 0.7456,
    0.7396, 0.7603, 0.8773, 1.0147, 1.0789, 1.0452, 0.9789, 1.0231,
    1.0656, 1.0377, 1.006, 1.057, 1.0858, 1.0205, 0.875, 0.7544,
    0.7283, 0.7383, 0.7516, 0.7669, 0.7873, 0.8053, 0.8265, 0.8651,
];

fn compute_engine_shape_radii(shape: EngineShapeId) -> [f64; 64] {
    match shape {
        EngineShapeId::Cercle => PROFILE_ORIGINAL_SUNNY_DAISY,
        EngineShapeId::Galet => PROFILE_ORIGINAL_SUNNY_LEMON,
        EngineShapeId::Squircle => PROFILE_ORIGINAL_CHERRY_BLOSSOM,
        EngineShapeId::Capsule => PROFILE_ORIGINAL_SWEET_PERSIMMON,
        EngineShapeId::Triangle => PROFILE_ORIGINAL_SWEET_PEACH,
        EngineShapeId::Hexagone => PROFILE_ORIGINAL_CRISP_APPLE,
        EngineShapeId::Nuage => PROFILE_ORIGINAL_CLOVER_BLOOM,
        EngineShapeId::Goutte => PROFILE_ORIGINAL_SWEET_FIG,
        EngineShapeId::Carre => PROFILE_ORIGINAL_SWEET_BERRY,
        EngineShapeId::Losange => PROFILE_ORIGINAL_LOTUS_BLOOM,
        EngineShapeId::Pentagone => PROFILE_ORIGINAL_TULIP_BLOOM,
        EngineShapeId::Fantome => PROFILE_ORIGINAL_COZY_PEAR,
        EngineShapeId::Meduse => PROFILE_ORIGINAL_BELLFLOWER,
        EngineShapeId::Poulpe => PROFILE_ORIGINAL_POMEGRANATE,
    }
}

static ENGINE_SHAPES_TABLE: LazyLock<[[f64; 64]; 14]> = LazyLock::new(|| {
    let mut table = [[0.0; 64]; 14];
    for (idx, shape) in EngineShapeId::ALL.iter().copied().enumerate() {
        table[idx] = compute_engine_shape_radii(shape);
    }
    table
});

#[inline]
pub(crate) const fn engine_shape_index(shape: EngineShapeId) -> usize {
    match shape {
        EngineShapeId::Cercle => 0,
        EngineShapeId::Galet => 1,
        EngineShapeId::Squircle => 2,
        EngineShapeId::Capsule => 3,
        EngineShapeId::Triangle => 4,
        EngineShapeId::Hexagone => 5,
        EngineShapeId::Nuage => 6,
        EngineShapeId::Goutte => 7,
        EngineShapeId::Carre => 8,
        EngineShapeId::Losange => 9,
        EngineShapeId::Pentagone => 10,
        EngineShapeId::Fantome => 11,
        EngineShapeId::Meduse => 12,
        EngineShapeId::Poulpe => 13,
    }
}

#[inline]
pub const fn bloub_to_engine_shape(shape: BloubShape) -> EngineShapeId {
    match shape {
        BloubShape::Cercle => EngineShapeId::Cercle,
        BloubShape::Galet => EngineShapeId::Galet,
        BloubShape::Squircle => EngineShapeId::Squircle,
        BloubShape::Capsule => EngineShapeId::Capsule,
        BloubShape::Triangle => EngineShapeId::Triangle,
        BloubShape::Hexagone => EngineShapeId::Hexagone,
        BloubShape::Nuage => EngineShapeId::Nuage,
        BloubShape::Carre => EngineShapeId::Carre,
        BloubShape::Losange => EngineShapeId::Losange,
        BloubShape::Pentagone => EngineShapeId::Pentagone,
        BloubShape::Fantome => EngineShapeId::Fantome,
        BloubShape::Meduse => EngineShapeId::Meduse,
        BloubShape::Poulpe => EngineShapeId::Poulpe,
    }
}

/// Returns the precomputed 64-ray silhouette profile for any of the 14 `EngineShapeId`s.
#[inline]
pub fn engine_shape_radii(shape: EngineShapeId) -> [f64; 64] {
    ENGINE_SHAPES_TABLE[engine_shape_index(shape)]
}

/// Returns the precomputed 64-ray silhouette profile for any of the 13 `BloubShape`s.
#[inline]
pub fn bloub_shape_radii(shape: BloubShape) -> [f64; 64] {
    engine_shape_radii(bloub_to_engine_shape(shape))
}

/// Parses an engine shape identifier (`"cercle".."poulpe"`, `"goutte"`, or original semantic aliases).
pub fn parse_engine_shape(raw: &str) -> Option<EngineShapeId> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if matches!(
        trimmed.as_str(),
        "goutte" | "fig" | "sweet_fig" | "sweet-fig" | "dew" | "amrita_dew" | "amrita-dew"
    ) {
        return Some(EngineShapeId::Goutte);
    }
    BloubShape::parse(&trimmed).map(bloub_to_engine_shape)
}

/// Continuous radial interpolation at arbitrary `angle_rad` (`je(radii, angle_rad)`).
#[inline]
pub fn radius_at_angle(radii: &[f64; 64], angle_rad: f64) -> f64 {
    let wrapped = (((angle_rad / TAU) % 1.0) + 1.0) % 1.0;
    let u = wrapped * 64.0;
    let i = u.floor() as usize;
    let frac = u - (i as f64);
    let r0 = radii[i % 64];
    let r1 = radii[(i + 1) % 64];
    r0 + (r1 - r0) * frac
}

/// Interpolates two silhouettes (`U(a, b, t)`) using shortest-arc rotation wrapping.
pub fn lerp_silhouette(a: &Silhouette, b: &Silhouette, t: f64) -> Silhouette {
    let mut radii = [0.0; 64];
    for i in 0..64 {
        radii[i] = a.radii[i] + (b.radii[i] - a.radii[i]) * t;
    }
    let da = wrap_pi(b.rot - a.rot);
    Silhouette {
        radii,
        rot: a.rot + da * t,
        cx: a.cx + (b.cx - a.cx) * t,
        cy: a.cy + (b.cy - a.cy) * t,
        sx: a.sx + (b.sx - a.sx) * t,
        sy: a.sy + (b.sy - a.sy) * t,
    }
}

/// Projects the 64 polar rays of `sil` into Cartesian viewBox points (`ke(sil, scale)`).
pub fn project_silhouette_points(sil: &Silhouette, scale: f64) -> [(f64, f64); 64] {
    let basis = &*POLAR_BASIS;
    let (s, c) = sil.rot.sin_cos();
    let mut pts = [(0.0, 0.0); 64];
    for i in 0..64 {
        let r = sil.radii[i];
        let x0 = r * basis.cos[i];
        let y0 = r * basis.sin[i];
        let lx = x0 * c - y0 * s;
        let ly = x0 * s + y0 * c;
        pts[i] = (
            (lx * sil.sx + sil.cx) * scale,
            (ly * sil.sy + sil.cy) * scale,
        );
    }
    pts
}

/// Closed 64-segment Catmull-Rom (`t = 1/6`) cubic Bezier SVG path (`Ae`, `M...C...Z`).
pub fn silhouette_svg_path(sil: &Silhouette, scale: f64) -> String {
    let pts = project_silhouette_points(sil, scale);
    let mut out = String::with_capacity(2048);
    out.push('M');
    out.push_str(&fmt_svg_num(pts[0].0));
    out.push(' ');
    out.push_str(&fmt_svg_num(pts[0].1));
    for r in 0..64 {
        let a = pts[(r + 63) % 64];
        let o = pts[r];
        let s = pts[(r + 1) % 64];
        let c = pts[(r + 2) % 64];
        let c1x = o.0 + (s.0 - a.0) / 6.0;
        let c1y = o.1 + (s.1 - a.1) / 6.0;
        let c2x = s.0 - (c.0 - o.0) / 6.0;
        let c2y = s.1 - (c.1 - o.1) / 6.0;
        out.push('C');
        out.push_str(&fmt_svg_num(c1x));
        out.push(' ');
        out.push_str(&fmt_svg_num(c1y));
        out.push(' ');
        out.push_str(&fmt_svg_num(c2x));
        out.push(' ');
        out.push_str(&fmt_svg_num(c2y));
        out.push(' ');
        out.push_str(&fmt_svg_num(s.0));
        out.push(' ');
        out.push_str(&fmt_svg_num(s.1));
    }
    out.push('Z');
    out
}

/// Emits the closed 64-segment Catmull-Rom cubic Bezier silhouette into a GPUI `PathBuilder`.
/// Note: GPUI `0.2.2` `PathBuilder::cubic_bezier_to(to, ctrl1, ctrl2)` takes `to` FIRST.
pub fn emit_silhouette_gpui(
    builder: &mut PathBuilder,
    sil: &Silhouette,
    center: Point<Pixels>,
    px_per_vb: f32,
) {
    let pts = project_silhouette_points(sil, RAYON);
    let cx = f32::from(center.x);
    let cy = f32::from(center.y);
    let map_pt = |(vx, vy): (f64, f64)| -> Point<Pixels> {
        point(
            px(cx + (vx as f32) * px_per_vb),
            px(cy + (vy as f32) * px_per_vb),
        )
    };
    builder.move_to(map_pt(pts[0]));
    for r in 0..64 {
        let a = pts[(r + 63) % 64];
        let o = pts[r];
        let s = pts[(r + 1) % 64];
        let c = pts[(r + 2) % 64];
        let c1 = (o.0 + (s.0 - a.0) / 6.0, o.1 + (s.1 - a.1) / 6.0);
        let c2 = (s.0 - (c.0 - o.0) / 6.0, s.1 - (c.1 - o.1) / 6.0);
        builder.cubic_bezier_to(map_pt(s), map_pt(c1), map_pt(c2));
    }
    builder.close();
}

/// Builds a filled GPUI `Path<Pixels>` for `sil` centered at `center` with `px_per_vb` scale.
pub fn silhouette_gpui_path(
    sil: &Silhouette,
    center: Point<Pixels>,
    px_per_vb: f32,
) -> Option<Path<Pixels>> {
    if !px_per_vb.is_finite() || px_per_vb <= 0.0 {
        return None;
    }
    let mut builder = PathBuilder::fill();
    emit_silhouette_gpui(&mut builder, sil, center, px_per_vb);
    builder.build().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_round2_matches_ecmascript_math_round() {
        assert_eq!(js_round2(0.0), 0.0);
        assert_eq!(js_round2(-0.0), 0.0);
        assert_eq!(js_round2(-0.005), 0.0);
        assert_eq!(js_round2(-0.0051), -0.01);
        assert_eq!(js_round2(1.005), 1.0);
        assert_eq!(js_round2(0.125), 0.13);
        assert_eq!(js_round2(-0.125), -0.12);
        assert_eq!(fmt_svg_num(-0.004), "0");
    }

    #[test]
    fn all_14_engine_shapes_match_original_fabushi_invariants() {
        let mut profiles = Vec::with_capacity(EngineShapeId::ALL.len());
        for shape in EngineShapeId::ALL {
            let radii = engine_shape_radii(shape);
            assert_eq!(radii.len(), 64);
            assert!(
                radii.iter().all(|r| r.is_finite() && *r > 0.55 && *r < 1.25),
                "out-of-range radius for {shape:?}"
            );
            assert_eq!(parse_engine_shape(shape.as_str()), Some(shape));
            assert_eq!(parse_engine_shape(shape.semantic_alias()), Some(shape));
            profiles.push((shape, radii));
        }
        // Every silhouette must be geometrically distinct
        for i in 0..profiles.len() {
            for j in (i + 1)..profiles.len() {
                let max_diff = profiles[i]
                    .1
                    .iter()
                    .zip(profiles[j].1.iter())
                    .map(|(a, b)| (a - b).abs())
                    .fold(0.0_f64, f64::max);
                assert!(
                    max_diff > 0.015,
                    "shapes {:?} and {:?} are unexpectedly identical (max_diff={max_diff})",
                    profiles[i].0,
                    profiles[j].0
                );
            }
        }
        // Golden checks for Sweet Persimmon (Capsule) and Sweet Peach (Triangle)
        let persimmon = engine_shape_radii(EngineShapeId::Capsule);
        assert!((persimmon[0] - 1.0063).abs() < 1e-4);
        assert!(persimmon[0] > persimmon[16]);
        let peach = engine_shape_radii(EngineShapeId::Triangle);
        let expected = [0.9914, 1.007, 1.0158, 1.0159];
        for (got, exp) in peach[..4].iter().zip(expected.iter()) {
            assert!((got - exp).abs() < 1e-4, "got {got}, expected {exp}");
        }
        let svg = silhouette_svg_path(&Silhouette::from_radii(peach), RAYON);
        assert!(svg.starts_with('M') && svg.ends_with('Z'));
        assert_eq!(svg.chars().filter(|&ch| ch == 'C').count(), 64);
    }
}
