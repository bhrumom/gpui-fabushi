//! SVG path builders for Bloub eye capsules; pure eyefit math & expressions re-exported from `fabushi_ui_specs::avatar`.

pub use fabushi_ui_specs::avatar::eyefit_data::*;
pub use fabushi_ui_specs::avatar::eyefit_fit::*;

use super::silhouettes::fmt_svg_num;

/// Local eye capsule SVG path `Ie(W, H)` where `W` and `H` are in viewBox units (`eye.w`, `eye.h`).
pub fn eye_capsule_svg_path(w: f64, h: f64) -> String {
    let hw = w.max(0.01) * 0.5;
    let hh = h.max(0.01) * 0.5;
    let cr = hw.min(hh);
    let t = fmt_svg_num;
    format!(
        "M{} {}A{} {} 0 0 1 {} {}L{} {}A{} {} 0 0 1 {} {}L{} {}A{} {} 0 0 1 {} {}L{} {}A{} {} 0 0 1 {} {}Z",
        t(-hw), t(-hh + cr), t(cr), t(cr), t(-hw + cr), t(-hh),
        t(hw - cr), t(-hh), t(cr), t(cr), t(hw), t(-hh + cr),
        t(hw), t(hh - cr), t(cr), t(cr), t(hw - cr), t(hh),
        t(-hw + cr), t(hh), t(cr), t(cr), t(-hw), t(hh - cr),
    )
}

/// Formats a 6-element affine matrix as SVG `matrix(a,b,c,d,tx,ty)`.
pub fn eye_matrix_svg_attr(matrix: &[f64; 6]) -> String {
    let t = fmt_svg_num;
    format!(
        "matrix({},{},{},{},{},{})",
        t(matrix[0]), t(matrix[1]), t(matrix[2]), t(matrix[3]), t(matrix[4]), t(matrix[5]),
    )
}
