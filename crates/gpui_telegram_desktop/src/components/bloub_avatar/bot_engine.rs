//! GPUI and SVG renderers for flat Bloub avatars; pure animation & pose engine re-exported from `fabushi_ui_specs::avatar`.

pub use fabushi_ui_specs::avatar::bot_engine::*;
pub use fabushi_ui_specs::avatar::bot_engine_eval::*;
pub use fabushi_ui_specs::avatar::bot_engine_pose::*;

use gpui::{Bounds, Div, Hsla, ParentElement, Path, PathBuilder, Pixels, Point, Styled, Window, canvas, div, linear_color_stop, linear_gradient, point, px, rgb};

use super::eyefit::{emit_eye_capsule_gpui, eye_capsule_svg_path, eye_matrix_svg_attr};
use super::silhouettes::{
    DEFAULT_PAPER, NOTIF_BLUE, RAYON, Silhouette, VIEW_BOX, VIEW_BOX_STR, alert_drop_points, fmt_svg_num,
    project_silhouette_points,
};

fn parse_hex_u32(raw: &str, fallback: u32) -> u32 {
    let s = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if !s.is_ascii() {
        return fallback;
    }
    match s.len() {
        6 | 8 => u32::from_str_radix(&s[..6], 16).unwrap_or(fallback),
        3 => {
            let mut out = 0u32;
            for b in s.bytes() {
                let Some(d) = (b as char).to_digit(16) else {
                    return fallback;
                };
                out = (out << 8) | (d << 4) | d;
            }
            out
        }
        _ => fallback,
    }
}

fn mix_hex_str(a_hex: &str, b_hex: &str, t: f64) -> String {
    let u = t.clamp(0.0, 1.0);
    let ca = parse_hex_u32(a_hex, 0xf9f9f9);
    let cb = parse_hex_u32(b_hex, 0x0a0a0c);
    let ch = |shift: u32| -> u8 {
        let va = ((ca >> shift) & 0xff) as f64;
        let vb = ((cb >> shift) & 0xff) as f64;
        (va + (vb - va) * u).round().clamp(0.0, 255.0) as u8
    };
    format!("#{:02x}{:02x}{:02x}", ch(16), ch(8), ch(0))
}

fn append_svg_dots(out: &mut String, dots: &[DotSample], ink_hex: &str, paper_hex: &str) {
    for dot in dots {
        if dot.opacity <= 0.001 {
            continue;
        }
        let fill = match dot.depth {
            Some(depth) => mix_hex_str(paper_hex, ink_hex, depth),
            None => ink_hex.to_string(),
        };
        if let Some(ref d_path) = dot.d {
            out.push_str(&format!(
                "<path d=\"{}\" transform=\"translate({} {}) rotate({}) scale(100)\" fill=\"{}\" opacity=\"{}\"/>",
                d_path,
                fmt_svg_num(dot.x),
                fmt_svg_num(dot.y),
                fmt_svg_num(dot.rot_deg),
                fill,
                fmt_svg_num(dot.opacity),
            ));
        } else {
            out.push_str(&format!(
                "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"{}\" opacity=\"{}\"/>",
                fmt_svg_num(dot.x),
                fmt_svg_num(dot.y),
                fmt_svg_num(dot.r),
                fill,
                fmt_svg_num(dot.opacity),
            ));
        }
    }
}

/// Renders a complete standalone SVG (`viewBox="-158 -158 316 316"`) for a flat `BloubFrameSample`.
pub fn render_flat_svg(sample: &BloubFrameSample, ink_hex: &str, paper_hex: &str) -> String {
    let ink = if ink_hex.trim().is_empty() {
        "#0a0a0c"
    } else {
        ink_hex.trim()
    };
    let paper = if paper_hex.trim().is_empty() {
        DEFAULT_PAPER
    } else {
        paper_hex.trim()
    };

    let mut out = String::with_capacity(4096);
    out.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{VIEW_BOX_STR}\" aria-hidden=\"true\" focusable=\"false\">"
    ));

    out.push_str("<defs>");
    for (idx, arc) in sample.arcs.iter().enumerate() {
        let g = &arc.gradient;
        out.push_str(&format!(
            "<linearGradient id=\"bloub-grad-{idx}\" gradientUnits=\"userSpaceOnUse\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\">",
            fmt_svg_num(g.x1),
            fmt_svg_num(g.y1),
            fmt_svg_num(g.x2),
            fmt_svg_num(g.y2),
        ));
        out.push_str(&format!(
            "<stop offset=\"0%\" stop-color=\"{}\"/>",
            g.stops[0]
        ));
        out.push_str(&format!(
            "<stop offset=\"50%\" stop-color=\"{}\"/>",
            g.stops[1]
        ));
        out.push_str(&format!(
            "<stop offset=\"100%\" stop-color=\"{}\"/>",
            g.stops[2]
        ));
        out.push_str("</linearGradient>");
    }
    out.push_str("<mask id=\"bloub-body-mask\"><rect x=\"-158\" y=\"-158\" width=\"316\" height=\"316\" fill=\"#ffffff\"/>");
    for eye in &sample.eyes {
        if !eye.culled && eye.alpha > 0.001 {
            out.push_str(&format!(
                "<path d=\"{}\" transform=\"{}\" fill=\"#000000\" fill-opacity=\"{}\"/>",
                eye_capsule_svg_path(eye.w, eye.h),
                eye_matrix_svg_attr(&eye.matrix),
                fmt_svg_num(eye.alpha),
            ));
        }
    }
    if let Some(notif) = sample.notif {
        out.push_str(&format!(
            "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"#000000\"/>",
            fmt_svg_num(notif.x),
            fmt_svg_num(notif.y),
            fmt_svg_num(notif.notch),
        ));
    }
    out.push_str("</mask>");
    if let Some(notif) = sample.notif {
        out.push_str(&format!(
            "<mask id=\"bloub-paper-mask\"><rect x=\"-158\" y=\"-158\" width=\"316\" height=\"316\" fill=\"#ffffff\"/><circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"#000000\"/></mask>",
            fmt_svg_num(notif.x),
            fmt_svg_num(notif.y),
            fmt_svg_num(notif.notch),
        ));
    }
    out.push_str("</defs>");

    out.push_str("<g data-layer=\"arcs-back\">");
    for (idx, arc) in sample.arcs.iter().enumerate() {
        if !arc.back.is_empty() && arc.opacity > 0.001 {
            out.push_str(&format!(
                "<path d=\"{}\" fill=\"none\" stroke=\"url(#bloub-grad-{idx})\" stroke-width=\"{}\" stroke-linecap=\"round\" stroke-linejoin=\"round\" opacity=\"{}\"/>",
                arc.back,
                fmt_svg_num(arc.width),
                fmt_svg_num(arc.opacity),
            ));
        }
    }
    out.push_str("</g>");

    if sample.dots_behind {
        out.push_str("<g data-layer=\"dots-back\">");
        append_svg_dots(&mut out, &sample.dots, ink, paper);
        out.push_str("</g>");
    }

    out.push_str("<g data-layer=\"body\">");
    if sample.notif.is_some() {
        out.push_str(&format!(
            "<path d=\"{}\" fill=\"{paper}\" opacity=\"{}\" mask=\"url(#bloub-paper-mask)\"/>",
            sample.body_path,
            fmt_svg_num(sample.body_alpha),
        ));
    } else {
        out.push_str(&format!(
            "<path d=\"{}\" fill=\"{paper}\" opacity=\"{}\"/>",
            sample.body_path,
            fmt_svg_num(sample.body_alpha),
        ));
    }
    out.push_str(&format!(
        "<path d=\"{}\" fill=\"{ink}\" opacity=\"{}\" mask=\"url(#bloub-body-mask)\"/>",
        sample.body_path,
        fmt_svg_num(sample.body_alpha),
    ));
    out.push_str("</g>");

    if !sample.dots_behind && !sample.dots.is_empty() {
        out.push_str("<g data-layer=\"dots-front\">");
        append_svg_dots(&mut out, &sample.dots, ink, paper);
        out.push_str("</g>");
    }

    if let Some(notif) = sample.notif {
        out.push_str(&format!(
            "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"{NOTIF_BLUE}\"/>",
            fmt_svg_num(notif.x),
            fmt_svg_num(notif.y),
            fmt_svg_num(notif.r),
        ));
    }

    out.push_str("<g data-layer=\"arcs-front\">");
    for (idx, arc) in sample.arcs.iter().enumerate() {
        if !arc.front.is_empty() && arc.opacity > 0.001 {
            out.push_str(&format!(
                "<path d=\"{}\" fill=\"none\" stroke=\"url(#bloub-grad-{idx})\" stroke-width=\"{}\" stroke-linecap=\"round\" stroke-linejoin=\"round\" opacity=\"{}\"/>",
                arc.front,
                fmt_svg_num(arc.width),
                fmt_svg_num(arc.opacity),
            ));
        }
    }
    out.push_str("</g></svg>");
    out
}

fn emit_vb_circle(
    builder: &mut PathBuilder,
    center: Point<Pixels>,
    px_per_vb: f32,
    vx: f64,
    vy: f64,
    vr: f64,
) {
    const K: f32 = 0.55228475;
    let cx = f32::from(center.x) + (vx as f32) * px_per_vb;
    let cy = f32::from(center.y) + (vy as f32) * px_per_vb;
    let r = (vr as f32) * px_per_vb;
    let k = r * K;

    builder.move_to(point(px(cx), px(cy - r)));
    builder.cubic_bezier_to(
        point(px(cx + r), px(cy)),
        point(px(cx + k), px(cy - r)),
        point(px(cx + r), px(cy - k)),
    );
    builder.cubic_bezier_to(
        point(px(cx), px(cy + r)),
        point(px(cx + r), px(cy + k)),
        point(px(cx + k), px(cy + r)),
    );
    builder.cubic_bezier_to(
        point(px(cx - r), px(cy)),
        point(px(cx - k), px(cy + r)),
        point(px(cx - r), px(cy + k)),
    );
    builder.cubic_bezier_to(
        point(px(cx), px(cy - r)),
        point(px(cx - r), px(cy - k)),
        point(px(cx - k), px(cy - r)),
    );
    builder.close();
}

fn build_notched_body_gpui_path(
    sil: &Silhouette,
    notif: Option<NotifSample>,
    center: Point<Pixels>,
    px_per_vb: f32,
) -> Option<gpui::Path<Pixels>> {
    let Some(n) = notif else {
        return super::silhouettes::silhouette_gpui_path(sil, center, px_per_vb);
    };
    let anchors = project_silhouette_points(sil, RAYON);
    let cx = f32::from(center.x);
    let cy = f32::from(center.y);
    let mut builder = PathBuilder::fill();
    let mut first = true;

    for r in 0..64 {
        let a = anchors[(r + 63) % 64];
        let o = anchors[r];
        let s = anchors[(r + 1) % 64];
        let c = anchors[(r + 2) % 64];
        let c1 = (o.0 + (s.0 - a.0) / 6.0, o.1 + (s.1 - a.1) / 6.0);
        let c2 = (s.0 - (c.0 - o.0) / 6.0, s.1 - (c.1 - o.1) / 6.0);
        for sub in 0..4 {
            let t = (sub as f64) * 0.25;
            let u = 1.0 - t;
            let mut vx =
                u * u * u * o.0 + 3.0 * u * u * t * c1.0 + 3.0 * u * t * t * c2.0 + t * t * t * s.0;
            let mut vy =
                u * u * u * o.1 + 3.0 * u * u * t * c1.1 + 3.0 * u * t * t * c2.1 + t * t * t * s.1;
            let dx = vx - n.x;
            let dy = vy - n.y;
            let dist = dx.hypot(dy);
            if dist < n.notch {
                if dist > 1e-6 {
                    vx = n.x + (dx / dist) * n.notch;
                    vy = n.y + (dy / dist) * n.notch;
                } else {
                    let norm = n.x.hypot(n.y).max(1e-6);
                    vx = n.x - (n.x / norm) * n.notch;
                    vy = n.y - (n.y / norm) * n.notch;
                }
            }
            let pt = point(
                px(cx + (vx as f32) * px_per_vb),
                px(cy + (vy as f32) * px_per_vb),
            );
            if first {
                builder.move_to(pt);
                first = false;
            } else {
                builder.line_to(pt);
            }
        }
    }
    builder.close();
    builder.build().ok()
}

fn paint_arc_layer(
    arcs: &[OrbitalArcSample],
    back: bool,
    center: Point<Pixels>,
    px_per_vb: f32,
    window: &mut Window,
) {
    let cx = f32::from(center.x);
    let cy = f32::from(center.y);
    for arc in arcs {
        if arc.opacity <= 0.001 {
            continue;
        }
        let polylines = if back {
            &arc.back_polylines
        } else {
            &arc.front_polylines
        };
        if polylines.is_empty() {
            continue;
        }
        let stroke_px = ((arc.width as f32) * px_per_vb).max(0.75);
        let c0: Hsla = rgb(parse_hex_u32(&arc.gradient.stops[0], 0x3b93f0)).into();
        let c2: Hsla = rgb(parse_hex_u32(&arc.gradient.stops[2], 0x8b5cf6)).into();
        let op = arc.opacity.clamp(0.0, 1.0) as f32;
        let angle_deg = (arc.gradient.y2 - arc.gradient.y1)
            .atan2(arc.gradient.x2 - arc.gradient.x1)
            .to_degrees() as f32
            + 90.0;

        for poly in polylines {
            if poly.len() < 2 {
                continue;
            }
            let mut sb = PathBuilder::stroke(px(stroke_px));
            sb.move_to(point(
                px(cx + (poly[0].0 as f32) * px_per_vb),
                px(cy + (poly[0].1 as f32) * px_per_vb),
            ));
            for &(vx, vy) in &poly[1..] {
                sb.line_to(point(
                    px(cx + (vx as f32) * px_per_vb),
                    px(cy + (vy as f32) * px_per_vb),
                ));
            }
            if let Ok(path) = sb.build() {
                window.paint_path(
                    path,
                    linear_gradient(
                        angle_deg,
                        linear_color_stop(c0.opacity(op), 0.0),
                        linear_color_stop(c2.opacity(op), 1.0),
                    ),
                );
            }
        }
    }
}

fn paint_dots_gpui(
    dots: &[DotSample],
    ink_hex: &str,
    paper_hex: &str,
    center: Point<Pixels>,
    px_per_vb: f32,
    window: &mut Window,
) {
    let cx = f32::from(center.x);
    let cy = f32::from(center.y);
    for dot in dots {
        if dot.opacity <= 0.001 {
            continue;
        }
        let hex = match dot.depth {
            Some(depth) => mix_hex_str(paper_hex, ink_hex, depth),
            None => ink_hex.to_string(),
        };
        let fill: Hsla = rgb(parse_hex_u32(&hex, 0x0a0a0c)).into();
        let op = dot.opacity.clamp(0.0, 1.0) as f32;

        if dot.d.is_some() {
            let pts = alert_drop_points();
            let (sr, cr) = dot.rot_deg.to_radians().sin_cos();
            let mut b = PathBuilder::fill();
            for (idx, &(lx, ly)) in pts.iter().enumerate() {
                let rx = (lx * cr - ly * sr) * RAYON + dot.x;
                let ry = (lx * sr + ly * cr) * RAYON + dot.y;
                let pt = point(
                    px(cx + (rx as f32) * px_per_vb),
                    px(cy + (ry as f32) * px_per_vb),
                );
                if idx == 0 {
                    b.move_to(pt);
                } else {
                    b.line_to(pt);
                }
            }
            b.close();
            if let Ok(path) = b.build() {
                window.paint_path(path, fill.opacity(op));
            }
        } else {
            let mut b = PathBuilder::fill();
            emit_vb_circle(&mut b, center, px_per_vb, dot.x, dot.y, dot.r);
            if let Ok(path) = b.build() {
                window.paint_path(path, fill.opacity(op));
            }
        }
    }
}

/// Paints a sampled flat `BloubBot` directly onto a GPUI `Window` within `bounds`.
pub fn paint_flat_bloub(
    bounds: Bounds<Pixels>,
    sample: &BloubFrameSample,
    ink_hex: &str,
    paper_hex: &str,
    outline: Option<(Hsla, f32)>,
    window: &mut Window,
) {
    let bw = f32::from(bounds.size.width);
    let bh = f32::from(bounds.size.height);
    let side = bw.min(bh);
    if !side.is_finite() || side <= 0.5 {
        return;
    }

    let center = point(
        px(f32::from(bounds.origin.x) + bw * 0.5),
        px(f32::from(bounds.origin.y) + bh * 0.5),
    );
    let px_per_vb = (side * 1.28) / (VIEW_BOX as f32);
    let ink_color: Hsla = rgb(parse_hex_u32(ink_hex, 0x0a0a0c)).into();
    let paper_color: Hsla = rgb(parse_hex_u32(paper_hex, 0xf9f9f9)).into();
    let body_op = sample.body_alpha.clamp(0.0, 1.0) as f32;

    paint_arc_layer(&sample.arcs, true, center, px_per_vb, window);

    if sample.dots_behind && !sample.dots.is_empty() {
        paint_dots_gpui(&sample.dots, ink_hex, paper_hex, center, px_per_vb, window);
    }

    if body_op > 0.001 {
        if let Some((outline_color, width_px)) = outline {
            if width_px > 0.0 {
                let mut ob = PathBuilder::stroke(px(width_px * 2.0));
                super::silhouettes::emit_silhouette_gpui(
                    &mut ob,
                    &sample.silhouette,
                    center,
                    px_per_vb,
                );
                if let Ok(path) = ob.build() {
                    window.paint_path(path, outline_color);
                }
            }
        }
        if let Some(paper_path) =
            build_notched_body_gpui_path(&sample.silhouette, sample.notif, center, px_per_vb)
        {
            window.paint_path(paper_path, paper_color.opacity(body_op));
        }
        if let Some(ink_path) =
            build_notched_body_gpui_path(&sample.silhouette, sample.notif, center, px_per_vb)
        {
            window.paint_path(ink_path, ink_color.opacity(body_op));
        }
        for eye in &sample.eyes {
            if eye.culled || eye.alpha <= 0.001 {
                continue;
            }
            let mut eb = PathBuilder::fill();
            emit_eye_capsule_gpui(&mut eb, eye, center, px_per_vb);
            if let Ok(epath) = eb.build() {
                let eye_op = (eye.alpha.clamp(0.0, 1.0) as f32) * body_op;
                window.paint_path(epath, paper_color.opacity(eye_op));
            }
        }
    }

    if !sample.dots_behind && !sample.dots.is_empty() {
        paint_dots_gpui(&sample.dots, ink_hex, paper_hex, center, px_per_vb, window);
    }

    if let Some(notif) = sample.notif {
        let notif_color: Hsla = rgb(parse_hex_u32(NOTIF_BLUE, 0x2496e8)).into();
        let mut nb = PathBuilder::fill();
        emit_vb_circle(&mut nb, center, px_per_vb, notif.x, notif.y, notif.r);
        if let Ok(npath) = nb.build() {
            window.paint_path(npath, notif_color);
        }
    }

    paint_arc_layer(&sample.arcs, false, center, px_per_vb, window);
}

/// Renders a stateless GPUI `Div` element drawing the flat vector `BloubFrameSample`.
pub fn render_flat_bloub_element(
    sample: &BloubFrameSample,
    ink_hex: &str,
    paper_hex: &str,
    size_px: f32,
) -> Div {
    let safe_size = if size_px.is_finite() && size_px > 0.0 {
        size_px
    } else {
        32.0
    };
    let sample_owned = sample.clone();
    let ink_owned = if ink_hex.trim().is_empty() {
        "#0a0a0c".to_string()
    } else {
        ink_hex.trim().to_string()
    };
    let paper_owned = if paper_hex.trim().is_empty() {
        DEFAULT_PAPER.to_string()
    } else {
        paper_hex.trim().to_string()
    };

    div()
        .relative()
        .w(px(safe_size))
        .h(px(safe_size))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _cx| {
                    paint_flat_bloub(
                        bounds,
                        &sample_owned,
                        &ink_owned,
                        &paper_owned,
                        None,
                        window,
                    );
                },
            )
            .w(px(safe_size))
            .h(px(safe_size)),
        )
}

