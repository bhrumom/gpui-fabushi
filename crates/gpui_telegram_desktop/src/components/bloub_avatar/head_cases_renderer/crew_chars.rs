//! Pure-code `tiny-skia` 2.5D editorial ink & Ben-Day halftone rendering for the
//! 18 Fabushi Crew &《山海经》characters: pre-bust afterimages, reverse-parallax
//! back props, chest/torso details, back head ornaments, and clipped head-surface
//! markings & textures.
//!
//! Enclosed helmet windows, facial hair, eyewear, and front headwear live in
//! `crew_chars_front.rs` so every module stays comfortably under 800 lines.

use std::f32::consts::PI;

use fabushi_ui_specs::avatar::head_cases::{HeadCaseId, HeadCaseSpec};
use tiny_skia::{FillRule, PathBuilder};

use super::canvas::{
    DrawCtx, HalftoneKind, ellipse_path, ink, lerp, push_arc, rect_path, rgb, rgb_arr, rgba,
};
use super::face_base::BustGeom;

/// Layer pre-bust FX drawn behind the entire character bust (Aviator Mach afterimages).
pub(super) fn draw_crew_pre_bust(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    if spec.id == HeadCaseId::Aviator && g.p_env > 0.1 {
        let dir = if g.yaw >= 0.0 { 1.0 } else { -1.0 };
        for k in [2.0_f32, 1.0_f32] {
            ctx.save();
            ctx.mul_alpha(0.22 * g.p_env / k);
            ctx.translate(-k * g.r * 0.22 * dir, 0.0);
            ctx.fill_ellipse(
                0.0, g.head_cy, g.rx * 1.06, g.ry * 1.04, 0.0, rgb(0xD9, 0x54, 0x34),
            );
            ctx.restore();
        }
    }
}

/// Layer A: reverse-parallax back props behind neck and head for Crew characters.
pub(super) fn draw_crew_back_prop(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    let (r, lw, rx, ry, head_cy) = (g.r, g.lw, g.rx, g.ry, g.head_cy);
    match spec.id {
        HeadCaseId::Kitsune => {
            let mut pb = PathBuilder::new();
            pb.move_to(-rx * 0.92, head_cy - ry * 0.38);
            pb.cubic_to(-rx * 1.38, head_cy + ry * 0.42, -rx * 1.32, head_cy + ry * 1.25, -rx * 1.15, head_cy + ry * 1.85);
            pb.line_to(rx * 1.15, head_cy + ry * 1.85);
            pb.cubic_to(rx * 1.32, head_cy + ry * 1.25, rx * 1.38, head_cy + ry * 0.42, rx * 0.92, head_cy - ry * 0.38);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb_arr(spec.hair_rgb)), lw, ink());
            }
        }
        HeadCaseId::Ronin => {
            let sway = (g.time * 2.2 + g.phase).sin() * r * 0.06;
            let mut pb = PathBuilder::new();
            pb.move_to(-r * 0.15, head_cy - ry * 0.86);
            pb.quad_to(-r * 0.44 + sway, head_cy - ry * 1.38, r * 0.24 + sway, head_cy - ry * 1.22);
            pb.quad_to(r * 0.50 + sway, head_cy - ry * 0.90, r * 0.18, head_cy - ry * 0.72);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb_arr(spec.hair_rgb)), lw, ink());
            }
        }
        HeadCaseId::Oracle => {
            let mut pb = PathBuilder::new();
            pb.move_to(-r * 0.82, r * 1.28);
            pb.cubic_to(-r * 1.32, head_cy + ry * 0.38, -r * 1.34, head_cy - ry * 0.30, -r * 1.18, head_cy - ry * 0.68);
            pb.quad_to(-r * 0.66, head_cy - ry * 0.16, -r * 0.34, head_cy + ry * 0.86);
            pb.line_to(r * 0.34, head_cy + ry * 0.86);
            pb.quad_to(r * 0.66, head_cy - ry * 0.16, r * 1.18, head_cy - ry * 0.68);
            pb.cubic_to(r * 1.34, head_cy - ry * 0.30, r * 1.32, head_cy + ry * 0.38, r * 0.82, r * 1.28);
            pb.close();
            if let Some(collar) = pb.finish() {
                ctx.fill_path(&collar, rgb(0xA6, 0x34, 0x2E));
                ctx.apply_halftone_clipped(&collar, FillRule::Winding, HalftoneKind::Medium, 0.42);
                ctx.stroke_path(&collar, lw, ink());
            }
            let gold = rgb(0xD8, 0xAF, 0x4B);
            ctx.stroke_quad(-r * 1.10, head_cy - ry * 0.52, -r * 0.96, head_cy + ry * 0.34, -r * 0.62, r * 1.12, lw * 0.9, gold);
            ctx.stroke_quad(r * 1.10, head_cy - ry * 0.52, r * 0.96, head_cy + ry * 0.34, r * 0.62, r * 1.12, lw * 0.9, gold);
        }
        HeadCaseId::Aviator => {
            let (wave_amp, spd) = if g.p_env > 0.1 { (0.34_f32, 18.0_f32) } else { (0.10_f32, 3.2_f32) };
            let w1 = (g.time * spd + g.phase).sin() * r * wave_amp;
            let w2 = (g.time * spd * 1.2 + g.phase).cos() * r * wave_amp;
            let mut pb = PathBuilder::new();
            pb.move_to(r * 0.25, r * 0.78);
            pb.cubic_to(r * 0.92, r * 0.68 + w1, r * 1.28, r * 0.42 + w2, r * 1.58, r * 0.54 - w1 * 0.7);
            pb.line_to(r * 1.48, r * 0.86 - w1 * 0.4);
            pb.cubic_to(r * 1.10, r * 0.76 + w2 * 0.6, r * 0.78, r * 0.98 + w1 * 0.4, r * 0.25, r * 1.02);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb(0xC9, 0x44, 0x36)), lw, ink());
            }
        }
        HeadCaseId::Tiger => {
            let sw = (g.time * 2.8 + g.phase).sin() * r * 0.08;
            let mut pb = PathBuilder::new();
            pb.move_to(-r * 0.72, head_cy - ry * 0.25);
            pb.quad_to(-r * 1.26, head_cy + r * 0.10 + sw, -r * 1.40, head_cy + r * 0.56 + sw);
            pb.line_to(-r * 1.15, head_cy + r * 0.60 + sw);
            pb.quad_to(-r * 1.02, head_cy + r * 0.22, -r * 0.68, head_cy - ry * 0.08);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb(0xEC, 0xE6, 0xDA)), lw, ink());
            }
        }
        HeadCaseId::Shaman => {
            let mut pb = PathBuilder::new();
            pb.move_to(-rx * 0.94, head_cy - ry * 0.42);
            pb.quad_to(-rx * 1.26, head_cy + ry * 0.55, -rx * 0.98, head_cy + ry * 1.32);
            pb.line_to(rx * 0.98, head_cy + ry * 1.32);
            pb.quad_to(rx * 1.26, head_cy + ry * 0.55, rx * 0.94, head_cy - ry * 0.42);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb_arr(spec.hair_rgb)), lw, ink());
            }
        }
        HeadCaseId::Glitch => {
            for sgn in [-1.0_f32, 1.0_f32] {
                ctx.save();
                ctx.translate(sgn * r * 0.56, r * 0.62);
                ctx.rotate(sgn * 0.48);
                if let Some(shaft) = rect_path(-r * 0.065, -r * 1.06, r * 0.13, r * 1.24) {
                    ctx.stroke_and_fill(&shaft, Some(rgb(0xC7, 0xA2, 0x69)), lw * 0.9, ink());
                }
                let mut tip = PathBuilder::new();
                tip.move_to(-r * 0.075, -r * 1.06);
                tip.quad_to(0.0, -r * 1.42, r * 0.075, -r * 1.06);
                tip.close();
                if let Some(tp) = tip.finish() {
                    ctx.stroke_and_fill(&tp, Some(rgb(0x23, 0x20, 0x1E)), lw * 0.9, ink());
                }
                ctx.restore();
            }
        }
        HeadCaseId::Noir => {
            let mut pb = PathBuilder::new();
            pb.move_to(-r * 1.00, r * 1.15);
            pb.line_to(-r * 0.92, r * 0.36);
            pb.line_to(-r * 0.36, r * 0.66);
            pb.line_to(r * 0.36, r * 0.66);
            pb.line_to(r * 0.92, r * 0.36);
            pb.line_to(r * 1.00, r * 1.15);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb(0x5D, 0x55, 0x4B)), lw, ink());
            }
        }
        HeadCaseId::Phantom => {
            let mut pb = PathBuilder::new();
            pb.move_to(-r * 1.22, r * 1.32);
            pb.quad_to(-r * 1.16, r * 0.42, -r * 0.72, r * 0.48);
            pb.line_to(r * 0.72, r * 0.48);
            pb.quad_to(r * 1.16, r * 0.42, r * 1.22, r * 1.32);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb(0x1E, 0x21, 0x27)), lw, ink());
            }
        }
        HeadCaseId::Vinyl => {
            let mut pb = PathBuilder::new();
            push_arc(&mut pb, 0.0, head_cy - ry * 0.22, rx * 1.26, rx * 1.26, 0.0, PI * 0.86, PI * 2.14, true);
            pb.quad_to(rx * 1.32, head_cy + ry * 0.24, rx * 0.96, head_cy + ry * 0.38);
            pb.line_to(-rx * 0.96, head_cy + ry * 0.38);
            pb.quad_to(-rx * 1.32, head_cy + ry * 0.24, -rx * 1.26, head_cy - ry * 0.22);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb_arr(spec.hair_rgb)), lw, ink());
            }
        }
        _ => {}
    }
}

/// Layer B: torso chest details, medallions, scarves, bells, and Xuanwu's shoulder snake.
pub(super) fn draw_crew_chest(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom, chest_x: f32) {
    let (r, lw, neck_y, sh_y) = (g.r, g.lw, g.neck_y, g.sh_y);
    match spec.id {
        HeadCaseId::Astro => {
            ctx.stroke_and_fill_ellipse(
                chest_x * 0.22, neck_y + r * 0.22, r * 0.62, r * 0.16, 0.0,
                Some(rgb(0xC2, 0x9A, 0x52)), lw, ink(),
            );
            ctx.stroke_and_fill_round_rect(
                chest_x - r * 0.30, sh_y + r * 0.24, r * 0.60, r * 0.20, r * 0.04,
                Some(rgb_arr(spec.suit_accent_rgb)), lw * 0.85, ink(),
            );
        }
        HeadCaseId::Mecha => {
            let pulse = 0.78 + (g.time * 4.0 + g.phase).sin() * 0.22;
            let cy = sh_y + r * 0.40;
            ctx.stroke_and_fill_circle(chest_x, cy, r * 0.20, Some(rgb(0x6E, 0xE6, 0xF5)), lw, ink());
            ctx.fill_radial_glow(
                chest_x, cy, r * 0.54,
                &[(0.0, rgba(110, 230, 245, 0.52 * pulse)), (1.0, rgba(110, 230, 245, 0.0))],
            );
        }
        HeadCaseId::Kitsune | HeadCaseId::Ronin | HeadCaseId::Tiger => {
            let mut pb = PathBuilder::new();
            pb.move_to(-r * 0.42, neck_y + r * 0.16);
            pb.line_to(chest_x + r * 0.24, sh_y + r * 0.82);
            pb.move_to(r * 0.42, neck_y + r * 0.16);
            pb.line_to(chest_x - r * 0.14, sh_y + r * 0.56);
            if let Some(p) = pb.finish() {
                ctx.stroke_path(&p, lw * 2.4, rgb_arr(spec.suit_accent_rgb));
                ctx.stroke_path(&p, lw * 0.85, ink());
            }
        }
        HeadCaseId::Oracle => {
            let cy = sh_y + r * 0.34;
            ctx.stroke_and_fill_circle(chest_x, cy, r * 0.19, Some(rgb(0xD8, 0xAF, 0x4B)), lw, ink());
            let eye_col = if g.p_env > 0.1 { rgb(0x5E, 0xF2, 0xC2) } else { rgb(0x2E, 0x6F, 0x5E) };
            ctx.stroke_and_fill_ellipse(chest_x, cy, r * 0.11, r * 0.06, 0.0, Some(eye_col), lw * 0.75, ink());
        }
        HeadCaseId::Diver => {
            ctx.stroke_and_fill_ellipse(
                chest_x * 0.2, sh_y + r * 0.14, r * 0.88, r * 0.30, 0.0,
                Some(rgb(0xB7, 0x7D, 0x48)), lw, ink(),
            );
            for i in -2..=2 {
                let fi = i as f32;
                ctx.stroke_and_fill_circle(
                    chest_x * 0.2 + fi * r * 0.31,
                    sh_y + r * 0.24 - fi.abs() * r * 0.04,
                    r * 0.045,
                    Some(rgb(0xE5, 0xBC, 0x85)),
                    lw * 0.65,
                    ink(),
                );
            }
        }
        HeadCaseId::Aviator => {
            ctx.stroke_and_fill_ellipse(
                chest_x * 0.2, neck_y + r * 0.26, r * 0.52, r * 0.20, 0.0,
                Some(rgb(0xC9, 0x44, 0x36)), lw, ink(),
            );
        }
        HeadCaseId::Chef => {
            let mut pb = PathBuilder::new();
            pb.move_to(-r * 0.42, neck_y + r * 0.18);
            pb.quad_to(chest_x, sh_y + r * 0.40, r * 0.42, neck_y + r * 0.18);
            pb.line_to(chest_x + r * 0.14, sh_y + r * 0.48);
            pb.line_to(chest_x - r * 0.14, sh_y + r * 0.48);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb(0xBA, 0x3E, 0x34)), lw, ink());
            }
            for sgn in [-1.0_f32, 1.0_f32] {
                ctx.fill_circle(chest_x + sgn * r * 0.28, sh_y + r * 0.60, r * 0.055, ink());
            }
        }
        HeadCaseId::Catbot => {
            ctx.stroke_quad(
                -r * 0.44, neck_y + r * 0.20, chest_x, sh_y + r * 0.16, r * 0.44, neck_y + r * 0.20,
                lw * 3.0, rgb(0xC4, 0x3B, 0x32),
            );
            let (freq, amp) = if g.p_env > 0.1 { (26.0_f32, 0.14_f32) } else { (2.5_f32, 0.03_f32) };
            let bx = chest_x + (g.time * freq + g.phase).sin() * r * amp;
            let by = sh_y + r * 0.22;
            ctx.stroke_and_fill_circle(bx, by, r * 0.16, Some(rgb(0xE0, 0xB2, 0x48)), lw, ink());
            ctx.stroke_line(bx - r * 0.11, sh_y + r * 0.24, bx + r * 0.11, sh_y + r * 0.24, lw * 0.7, ink());
        }
        HeadCaseId::Noir => {
            let mut pb = PathBuilder::new();
            pb.move_to(chest_x, sh_y + r * 0.06);
            pb.line_to(chest_x - r * 0.11, sh_y + r * 0.66);
            pb.line_to(chest_x, sh_y + r * 0.82);
            pb.line_to(chest_x + r * 0.11, sh_y + r * 0.66);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb(0x22, 0x1F, 0x1D)), lw * 0.8, ink());
            }
        }
        HeadCaseId::Alchemist => {
            ctx.save();
            ctx.translate(chest_x + r * 0.42, sh_y + r * 0.40);
            ctx.rotate(0.24);
            ctx.stroke_and_fill_round_rect(
                -r * 0.10, -r * 0.18, r * 0.20, r * 0.34, r * 0.08,
                Some(rgb(0x7A, 0xD9, 0x8A)), lw * 0.85, ink(),
            );
            ctx.restore();
        }
        HeadCaseId::Phantom => {
            let silver = rgb(0x9E, 0xA4, 0xB0);
            ctx.stroke_arc(chest_x, sh_y + r * 0.40, r * 0.17, r * 0.17, 0.0, 0.4, PI - 0.4, lw * 1.1, silver);
            let mut pb = PathBuilder::new();
            pb.move_to(chest_x - r * 0.22, sh_y + r * 0.38);
            pb.line_to(chest_x, sh_y + r * 0.50);
            pb.line_to(chest_x + r * 0.22, sh_y + r * 0.38);
            if let Some(p) = pb.finish() {
                ctx.stroke_path(&p, lw * 1.1, silver);
            }
        }
        HeadCaseId::Turtle => draw_turtle_shoulder_snake(ctx, g),
        _ => {}
    }
}

/// Xuanwu's adorable peeking green shoulder snake tracking yaw + flicking crimson tongue.
fn draw_turtle_shoulder_snake(ctx: &mut DrawCtx, g: &BustGeom) {
    let (r, lw, sh_y, yaw) = (g.r, g.lw, g.sh_y, g.yaw);
    let sx = r * 0.78 - yaw * r * 0.10;
    let sy = sh_y + r * 0.12 + (g.time * 2.4 + g.phase).sin() * r * 0.04;
    ctx.stroke_quad(
        sx - r * 0.16, sy + r * 0.44, sx + r * 0.18, sy + r * 0.22, sx + r * 0.08, sy - r * 0.06,
        r * 0.21, rgb(0x4B, 0x8E, 0x6E),
    );
    ctx.stroke_and_fill_ellipse(
        sx + r * 0.08, sy - r * 0.10, r * 0.19, r * 0.14, yaw * 0.25,
        Some(rgb(0x5D, 0xA8, 0x83)), lw * 0.9, ink(),
    );
    ctx.fill_circle(sx + r * 0.10 + yaw * r * 0.06, sy - r * 0.12, r * 0.045, rgb(0xFF, 0xE3, 0x6E));
    ctx.fill_circle(sx + r * 0.11 + yaw * r * 0.07, sy - r * 0.12, r * 0.022, ink());
    let tongue_cycle = (g.time * 0.55 + g.phase).rem_euclid(3.2);
    if tongue_cycle < 0.28 || g.p_env > 0.2 {
        let tx = sx + r * 0.24 + yaw * r * 0.08;
        let ty = sy - r * 0.06;
        let mut pb = PathBuilder::new();
        pb.move_to(tx - r * 0.06, ty);
        pb.line_to(tx + r * 0.10, ty);
        pb.line_to(tx + r * 0.16, ty - r * 0.05);
        pb.move_to(tx + r * 0.10, ty);
        pb.line_to(tx + r * 0.16, ty + r * 0.05);
        if let Some(p) = pb.finish() {
            ctx.stroke_path(&p, lw * 0.8, rgb(0xC9, 0x3A, 0x34));
        }
    }
}

/// Shared 3D depth-sorted golden antler helper for Shaman (far antler behind head, near in front).
pub(super) fn draw_shaman_antler(ctx: &mut DrawCtx, g: &BustGeom, side: f32) {
    let (r, lw, yaw) = (g.r, g.lw, g.yaw);
    let base = g.proj(side * 0.62, -0.78, 1.0);
    let dir = side * (yaw * 0.65).cos() + yaw.sin() * 0.35;
    let (bx, by) = (base.x, base.y);
    let (m1x, m1y) = (bx + dir * r * 0.36, by - r * 0.42);
    let (t1x, t1y) = (m1x + dir * r * 0.22, m1y - r * 0.46);

    let mut pb = PathBuilder::new();
    pb.move_to(bx, by);
    pb.quad_to(bx + dir * r * 0.18, by - r * 0.25, m1x, m1y);
    pb.line_to(t1x, t1y);
    pb.move_to(m1x, m1y);
    pb.line_to(m1x - dir * r * 0.16, m1y - r * 0.36);
    pb.move_to(lerp(bx, m1x, 0.65), lerp(by, m1y, 0.65));
    pb.line_to(m1x + dir * r * 0.36, m1y - r * 0.12);

    if let Some(branch) = pb.finish() {
        let fill_col = if g.p_env > 0.05 { rgb(0xFF, 0xE8, 0x9B) } else { rgb(0xCE, 0xA5, 0x50) };
        ctx.stroke_path(&branch, lw * 3.0, ink());
        ctx.stroke_path(&branch, lw * 1.5, fill_col);
    }
}

/// Layer C (behind head volume): Turtle outer olive hood & Shaman far-side 3D antler.
pub(super) fn draw_crew_back_head_ornament(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    let (r, lw, rx, ry, head_cy) = (g.r, g.lw, g.rx, g.ry, g.head_cy);
    match spec.id {
        HeadCaseId::Turtle => {
            if let Some(hood) = ellipse_path(0.0, head_cy + ry * 0.02, rx * 1.24, ry * 1.20, 0.0) {
                ctx.fill_path(&hood, rgb(0x4E, 0x62, 0x4D));
                ctx.apply_halftone_clipped(&hood, FillRule::Winding, HalftoneKind::Medium, 0.42);
                ctx.stroke_path(&hood, lw, ink());
            }
            ctx.stroke_and_fill_ellipse(
                g.yaw.sin() * r * 0.14, head_cy + ry * 0.06, rx * 0.96, ry * 0.95, 0.0,
                Some(rgb(0x27, 0x31, 0x26)), lw * 0.9, ink(),
            );
        }
        HeadCaseId::Shaman => draw_shaman_antler(ctx, g, if g.yaw > 0.0 { 1.0 } else { -1.0 }),
        _ => {}
    }
}

/// Layer C (inside head clip after Ben-Day halftone): rosy cheeks & surface textures.
pub(super) fn draw_crew_head_surface(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    let (r, lw, rx, ry, head_cy) = (g.r, g.lw, g.rx, g.ry, g.head_cy);

    // Rosy editorial cheeks for joyful Crew figures
    if matches!(spec.id, HeadCaseId::Aviator | HeadCaseId::Chef | HeadCaseId::Shaman)
        || (spec.id == HeadCaseId::Kitsune && g.kitsune_mask_lift > 0.25)
    {
        let blush = if spec.id == HeadCaseId::Shaman {
            rgba(196, 68, 56, 0.34)
        } else {
            rgba(208, 104, 84, 0.26)
        };
        for sgn in [-1.0_f32, 1.0_f32] {
            let ch = g.proj(sgn * 0.48, 0.22, 1.0);
            if ch.z > 0.12 {
                ctx.fill_ellipse(ch.x, ch.y, r * 0.13 * ch.sx, r * 0.08, 0.0, blush);
            }
        }
    }

    match spec.id {
        HeadCaseId::Botanist => {
            let grain = rgba(42, 28, 16, 0.36);
            for i in -3..=3 {
                let lon = (i as f32) * 0.36;
                let p_top = g.proj(lon, -0.95, 1.0);
                let p_mid = g.proj(lon + 0.08, 0.0, 1.0);
                let p_bot = g.proj(lon - 0.04, 0.95, 1.0);
                if p_mid.z > -0.1 {
                    ctx.stroke_quad(p_top.x, p_top.y, p_mid.x, p_mid.y, p_bot.x, p_bot.y, lw * 0.72, grain);
                }
            }
            let kn = g.proj(-0.56, 0.34, 1.0);
            if kn.z > 0.15 {
                ctx.stroke_ellipse(kn.x, kn.y, r * 0.095 * kn.sx, r * 0.125, 0.2, lw * 0.72, grain);
            }
        }
        HeadCaseId::Phantom => {
            let jaw_l = g.proj(-0.46, 0.26, 1.0);
            let jaw_r = g.proj(0.46, 0.26, 1.0);
            let jaw_b = g.proj(0.0, 0.98, 1.0);
            let mut pb = PathBuilder::new();
            pb.move_to(jaw_l.x, jaw_l.y);
            pb.line_to(jaw_r.x, jaw_r.y);
            pb.quad_to(jaw_r.x * 0.85, jaw_b.y, jaw_b.x, jaw_b.y);
            pb.quad_to(jaw_l.x * 0.85, jaw_b.y, jaw_l.x, jaw_l.y);
            pb.close();
            if let Some(jaw) = pb.finish() {
                ctx.fill_path(&jaw, rgb_arr(spec.skin_rgb));
                ctx.apply_halftone_clipped(&jaw, FillRule::Winding, HalftoneKind::Medium, 1.0);
                ctx.stroke_path(&jaw, lw * 0.85, ink());
            }
            let ob = g.proj(0.0, -0.44, 1.01);
            if ob.z > 0.15 {
                ctx.stroke_quad(
                    ob.x - r * 0.38 * ob.sx, ob.y - r * 0.08,
                    ob.x, ob.y + r * 0.10,
                    ob.x + r * 0.38 * ob.sx, ob.y - r * 0.08,
                    lw * 0.9, rgba(205, 212, 224, 0.55),
                );
            }
        }
        HeadCaseId::Catbot => {
            let mz = g.proj(0.0, 0.36, 1.0);
            ctx.stroke_and_fill_ellipse(
                mz.x, mz.y + r * 0.10,
                rx * 0.56 * (0.65 + mz.sx * 0.35).clamp(0.5, 1.0), ry * 0.44, 0.0,
                Some(rgb(0xF2, 0xED, 0xE4)), lw * 0.8, ink(),
            );
        }
        HeadCaseId::Glitch => {
            let s_top = g.proj(0.28, -1.05, 1.05);
            let s_mid = g.proj(0.32, 0.0, 1.05);
            let s_bot = g.proj(0.22, 1.05, 1.05);
            let mut pb = PathBuilder::new();
            pb.move_to(s_top.x, s_top.y);
            pb.quad_to(s_mid.x, s_mid.y, s_bot.x, s_bot.y);
            pb.line_to(rx * 1.4, head_cy + ry * 1.3);
            pb.line_to(rx * 1.4, head_cy - ry * 1.3);
            pb.close();
            if let Some(split_area) = pb.finish() {
                ctx.fill_path(&split_area, rgb(0xB8, 0x3D, 0x35));
                ctx.apply_halftone_clipped(&split_area, FillRule::Winding, HalftoneKind::Medium, 0.34);
            }
            ctx.stroke_quad(s_top.x, s_top.y, s_mid.x, s_mid.y, s_bot.x, s_bot.y, lw * 0.9, ink());
        }
        HeadCaseId::Mecha => {
            let hl = g.proj(-0.35, 0.0, 1.0);
            ctx.fill_rect(hl.x - r * 0.11, head_cy - ry * 1.1, r * 0.22, ry * 2.2, rgba(255, 252, 245, 0.28));
            let j_l = g.proj(-0.95, 0.38, 1.0);
            let j_m = g.proj(0.0, 0.44, 1.0);
            let j_r = g.proj(0.95, 0.38, 1.0);
            ctx.stroke_quad(j_l.x, j_l.y, j_m.x, j_m.y, j_r.x, j_r.y, lw * 0.85, ink());
        }
        HeadCaseId::Kitsune if g.kitsune_mask_lift <= 0.25 => {
            let fm = g.proj(0.0, -0.50, 1.0);
            if fm.z > 0.1 {
                let mut pb = PathBuilder::new();
                pb.move_to(fm.x, fm.y - r * 0.16);
                pb.quad_to(fm.x + r * 0.11 * fm.sx, fm.y + r * 0.02, fm.x, fm.y + r * 0.12);
                pb.quad_to(fm.x - r * 0.11 * fm.sx, fm.y + r * 0.02, fm.x, fm.y - r * 0.16);
                pb.close();
                if let Some(p) = pb.finish() {
                    ctx.stroke_and_fill(&p, Some(rgb(0xC4, 0x3B, 0x32)), lw * 0.65, ink());
                }
            }
            for sgn in [-1.0_f32, 1.0_f32] {
                let em = g.proj(sgn * 0.44, -0.05, 1.0);
                if em.z > 0.08 {
                    let mut pb = PathBuilder::new();
                    pb.move_to(em.x - sgn * r * 0.12 * em.sx, em.y + r * 0.04);
                    pb.line_to(em.x + sgn * r * 0.22 * em.sx, em.y - r * 0.09);
                    pb.line_to(em.x + sgn * r * 0.14 * em.sx, em.y + r * 0.07);
                    pb.close();
                    if let Some(p) = pb.finish() {
                        ctx.fill_path(&p, rgb(0xC4, 0x3B, 0x32));
                    }
                }
            }
        }
        HeadCaseId::Ronin => {
            let sc = g.proj(0.42, 0.18, 1.0);
            if sc.z > 0.2 {
                ctx.stroke_line(
                    sc.x - r * 0.10 * sc.sx, sc.y - r * 0.12,
                    sc.x + r * 0.12 * sc.sx, sc.y + r * 0.12,
                    lw * 0.9, rgba(154, 58, 48, 0.72),
                );
            }
        }
        HeadCaseId::Alchemist => {
            let sm = g.proj(-0.46, 0.28, 1.0);
            if sm.z > 0.15 {
                ctx.fill_ellipse(sm.x, sm.y, r * 0.14 * sm.sx, r * 0.085, -0.3, rgba(35, 31, 27, 0.24));
            }
        }
        _ => {}
    }
}

/// Layer D: Enclosed helmet windows for Astro (sliding visor + antenna) & Diver (porthole).
pub(super) fn draw_crew_helmet_window(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    super::crew_chars_front::draw_crew_helmet_window(ctx, spec, g);
}

/// Layer E: Crew forehead third eye, facial hair (beards, mustaches, cig, leaf, whiskers) & eyewear.
pub(super) fn draw_crew_facial_hair_and_eyewear(
    ctx: &mut DrawCtx,
    spec: &HeadCaseSpec,
    g: &BustGeom,
) {
    super::crew_chars_front::draw_crew_facial_hair_and_eyewear(ctx, spec, g);
}

/// Layer F: Crew front hair, hats, masks, horns, ears, goggles, bands, and near antler.
pub(super) fn draw_crew_front_headwear(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    super::crew_chars_front::draw_crew_front_headwear(ctx, spec, g);
}
