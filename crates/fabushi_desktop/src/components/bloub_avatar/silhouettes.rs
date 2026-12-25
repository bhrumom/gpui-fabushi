//! GPUI path builders for Bloub silhouettes; pure geometry & math re-exported from `fabushi_ui_specs::avatar::silhouettes`.

pub use fabushi_ui_specs::avatar::silhouettes::*;

use gpui::{Path, PathBuilder, Pixels, Point, point, px};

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
