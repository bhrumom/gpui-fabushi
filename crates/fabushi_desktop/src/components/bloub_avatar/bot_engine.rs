//! GPUI and SVG renderers for flat Bloub avatars; pure animation & pose engine re-exported from `fabushi_ui_specs::avatar`.

pub use fabushi_ui_specs::avatar::bot_engine::*;
pub use fabushi_ui_specs::avatar::bot_engine_eval::*;
pub use fabushi_ui_specs::avatar::bot_engine_pose::*;

use super::eyefit::{eye_capsule_svg_path, eye_matrix_svg_attr};
use super::silhouettes::{DEFAULT_PAPER, NOTIF_BLUE, VIEW_BOX_STR, fmt_svg_num};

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
