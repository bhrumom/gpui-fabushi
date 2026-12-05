//! GPUI path builders for Bloub eye capsules; pure eyefit math & expressions re-exported from `fabushi_ui_specs::avatar`.

pub use fabushi_ui_specs::avatar::eyefit_data::*;
pub use fabushi_ui_specs::avatar::eyefit_fit::*;

use gpui::{Path, PathBuilder, Pixels, Point, point, px};
use super::silhouettes::fmt_svg_num;

/// Emits an affine-transformed eye capsule into a GPUI `PathBuilder`.
/// Note: GPUI `0.2.2` `PathBuilder::cubic_bezier_to(to, ctrl1, ctrl2)` takes `to` FIRST.
pub fn emit_eye_capsule_gpui(
    builder: &mut PathBuilder,
    eye: &ComposedEyeTransform,
    center: Point<Pixels>,
    px_per_vb: f32,
) {
    let hw = eye.w.max(0.01) * 0.5;
    let hh = eye.h.max(0.01) * 0.5;
    let cr = hw.min(hh);
    let k = 0.55228475 * cr;
    let m = eye.matrix;
    let cx = f32::from(center.x);
    let cy = f32::from(center.y);
    let tf = |lx: f64, ly: f64| -> Point<Pixels> {
        let vx = m[0] * lx + m[2] * ly + m[4];
        let vy = m[1] * lx + m[3] * ly + m[5];
        point(
            px(cx + (vx as f32) * px_per_vb),
            px(cy + (vy as f32) * px_per_vb),
        )
    };

    builder.move_to(tf(-hw, -hh + cr));
    builder.cubic_bezier_to(
        tf(-hw + cr, -hh),
        tf(-hw, -hh + cr - k),
        tf(-hw + cr - k, -hh),
    );
    if hw - cr > 1e-6 {
        builder.line_to(tf(hw - cr, -hh));
    }
    builder.cubic_bezier_to(tf(hw, -hh + cr), tf(hw - cr + k, -hh), tf(hw, -hh + cr - k));
    if hh - cr > 1e-6 {
        builder.line_to(tf(hw, hh - cr));
    }
    builder.cubic_bezier_to(tf(hw - cr, hh), tf(hw, hh - cr + k), tf(hw - cr + k, hh));
    if hw - cr > 1e-6 {
        builder.line_to(tf(-hw + cr, hh));
    }
    builder.cubic_bezier_to(tf(-hw, hh - cr), tf(-hw + cr - k, hh), tf(-hw, hh - cr + k));
    builder.close();
}

/// Builds a filled GPUI `Path<Pixels>` for an affine-transformed eye capsule.
pub fn eye_capsule_gpui_path(
    eye: &ComposedEyeTransform,
    center: Point<Pixels>,
    px_per_vb: f32,
) -> Option<Path<Pixels>> {
    if eye.culled || eye.alpha <= 0.001 || !px_per_vb.is_finite() || px_per_vb <= 0.0 {
        return None;
    }
    let mut builder = PathBuilder::fill();
    emit_eye_capsule_gpui(&mut builder, eye, center, px_per_vb);
    builder.build().ok()
}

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
