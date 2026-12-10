//! Ambient micro-FX and all 18 bespoke click/emote power animations for Fabushi's
//! Crew &《山海经》characters (`Astro` through `Glitch`).

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use fabushi_ui_specs::avatar::head_cases::{HeadCaseId, HeadCaseSpec};
use tiny_skia::PathBuilder;

use super::canvas::{ComicGlyph, DrawCtx, ink, lerp, rgb, rgba, smoothstep};
use super::face_base::BustGeom;

/// Layer H: subtle continuous ambient micro-FX for Crew characters (smoke, bubbles, foxfire).
pub(super) fn draw_crew_ambient_fx(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    let (r, lw) = (g.r, g.lw);
    match spec.id {
        HeadCaseId::Noir => {
            for i in 0..3 {
                let fi = i as f32;
                let life = (g.time * 0.55 + fi * 0.33 + g.phase).rem_euclid(1.0);
                let sx = r * (0.46 + g.yaw.sin() * 0.34 + (life * 5.0 + fi).sin() * 0.13);
                let sy = r * (0.16 - life * 0.95);
                ctx.fill_circle(
                    sx,
                    sy,
                    r * (0.038 + life * 0.075),
                    rgba(60, 56, 52, (1.0 - life) * 0.26),
                );
            }
        }
        HeadCaseId::Diver => {
            for i in 0..2 {
                let fi = i as f32;
                let life = (g.time * 0.45 + fi * 0.5 + g.phase).rem_euclid(1.0);
                let bx = r * (0.18 + (life * 6.0 + fi).sin() * 0.10);
                let by = -r * (1.28 + life * 0.62);
                ctx.stroke_circle(
                    bx,
                    by,
                    r * (0.042 + life * 0.042),
                    (lw * 0.72).max(0.85),
                    rgba(42, 92, 108, (1.0 - life) * 0.50),
                );
            }
        }
        HeadCaseId::Kitsune => {
            let ang = g.time * 1.4 + g.phase;
            ctx.fill_circle(
                ang.cos() * r * 1.15,
                -r * 0.42 + (ang * 1.3).sin() * r * 0.24,
                r * 0.07,
                rgba(220, 96, 86, 0.30),
            );
        }
        HeadCaseId::Alchemist => {
            let life = (g.time * 0.8 + g.phase).rem_euclid(1.0);
            ctx.stroke_circle(
                r * (0.46 + (life * 6.0).sin() * 0.06),
                r * (0.86 - life * 0.52),
                r * 0.05,
                (lw * 0.72).max(0.85),
                rgba(74, 152, 86, (1.0 - life) * 0.55),
            );
        }
        _ => {}
    }
}

/// Layer H: all 18 Crew &《山海经》bespoke click/emote signature power overlays.
pub(super) fn draw_crew_power_fx(
    ctx: &mut DrawCtx,
    spec: &HeadCaseSpec,
    g: &BustGeom,
    show_bubbles: bool,
) {
    let (r, lw, p_t, p_env) = (g.r, g.lw, g.p_t, g.p_env);
    ctx.save();
    match spec.id {
        HeadCaseId::Astro => {
            for i in 0..6 {
                let fi = i as f32;
                let ang = (fi / 6.0) * TAU + g.time * 1.6;
                let dist = r * (1.14 + (g.time * 3.0 + fi).sin() * 0.14);
                ctx.fill_circle(
                    ang.cos() * dist,
                    -r * 0.28 + ang.sin() * dist * 0.72,
                    r * 0.052,
                    rgba(232, 184, 72, p_env),
                );
            }
            if show_bubbles {
                ctx.draw_comic_badge_dot(
                    r * 0.12,
                    -r * 1.62,
                    r,
                    lw,
                    p_env,
                    false,
                    ComicGlyph::Question,
                );
            }
        }
        HeadCaseId::Noir => {
            let slide = smoothstep(0.0, 0.22, p_t) * (1.0 - smoothstep(0.78, 1.0, p_t));
            ctx.save();
            ctx.translate(r * 0.32, -r * 0.32 + (1.0 - slide) * r * 0.9);
            ctx.mul_alpha(slide);
            ctx.stroke_line(
                r * 0.25,
                r * 0.25,
                r * 0.56,
                r * 0.64,
                lw * 2.8,
                rgb(0x52, 0x38, 0x26),
            );
            ctx.stroke_and_fill_circle(
                0.0,
                0.0,
                r * 0.36,
                Some(rgba(238, 246, 244, 0.84)),
                lw * 2.0,
                rgb(0xB5, 0x89, 0x3D),
            );
            ctx.stroke_circle(0.0, 0.0, r * 0.36, lw * 0.8, ink());
            ctx.stroke_and_fill_ellipse(
                0.0,
                0.0,
                r * 0.22,
                r * 0.19,
                0.0,
                Some(rgb(0xFA, 0xF7, 0xF0)),
                lw * 0.8,
                ink(),
            );
            ctx.fill_circle(g.yaw * r * 0.06, 0.0, r * 0.095, ink());
            ctx.restore();
            if show_bubbles {
                ctx.draw_comic_badge_dot(0.0, -r * 1.68, r, lw, p_env, true, ComicGlyph::Bars);
            }
        }
        HeadCaseId::Mecha => {
            let scan_y = -r * 0.52 + (g.time * 12.0).sin() * r * 0.36;
            ctx.stroke_line(
                -r * 1.25,
                scan_y,
                r * 1.25,
                scan_y,
                lw * 1.8,
                rgba(92, 224, 245, 0.85 * p_env),
            );
            if show_bubbles {
                ctx.draw_comic_badge_dot(
                    0.0,
                    -r * 1.62,
                    r,
                    lw,
                    p_env,
                    false,
                    ComicGlyph::Exclaim,
                );
            }
        }
        HeadCaseId::Botanist => {
            for i in 0..6 {
                let fi = i as f32;
                let ang = fi * 1.1 + g.time * 1.8;
                let px = ang.cos() * r * (0.85 + p_t * 0.55);
                let py = -r * 1.22 + (ang * 1.4).sin() * r * 0.32 + p_t * r * 0.45;
                let col = if i % 2 == 1 {
                    rgba(232, 115, 106, p_env)
                } else {
                    rgba(130, 184, 93, p_env)
                };
                ctx.fill_ellipse(px, py, r * 0.075, r * 0.042, ang, col);
            }
        }
        HeadCaseId::Kitsune => {
            ctx.save();
            ctx.mul_alpha(p_env);
            for i in 0..3 {
                let ang = ((i as f32) / 3.0) * TAU + g.time * 4.2;
                let fx = ang.cos() * r * 1.22;
                let fy = -r * 0.32 + ang.sin() * r * 0.62;
                let (cr, cg, cb) = if i == 1 {
                    (0xE6, 0x53, 0x46)
                } else {
                    (0x4C, 0xE0, 0xD2)
                };
                ctx.fill_radial_glow(
                    fx,
                    fy,
                    r * 0.28,
                    &[(0.0, rgb(cr, cg, cb)), (1.0, rgba(cr, cg, cb, 0.0))],
                );
                let mut wisp = PathBuilder::new();
                wisp.move_to(fx, fy - r * 0.16);
                wisp.quad_to(fx + r * 0.11, fy + r * 0.05, fx, fy + r * 0.12);
                wisp.quad_to(fx - r * 0.11, fy + r * 0.05, fx, fy - r * 0.16);
                wisp.close();
                if let Some(p) = wisp.finish() {
                    ctx.stroke_and_fill(
                        &p,
                        Some(rgb(0xFF, 0xFD, 0xF5)),
                        lw * 0.65,
                        rgb(cr, cg, cb),
                    );
                }
            }
            ctx.restore();
        }
        HeadCaseId::Ronin => {
            let sw = smoothstep(0.05, 0.26, p_t);
            let fade = 1.0 - smoothstep(0.50, 0.90, p_t);
            ctx.save();
            ctx.mul_alpha(fade);
            let end_x = lerp(-r * 1.45, r * 1.55, sw);
            ctx.stroke_quad(
                -r * 1.45,
                r * 0.26,
                0.0,
                -r * 0.62,
                end_x,
                -r * 0.78,
                lw * 3.4 * fade,
                rgb(0x38, 0xC8, 0xC4),
            );
            ctx.stroke_quad(
                -r * 1.45,
                r * 0.26,
                0.0,
                -r * 0.62,
                end_x,
                -r * 0.78,
                lw * 1.1,
                rgb(0xFF, 0xFD, 0xF5),
            );
            ctx.restore();
            if show_bubbles {
                ctx.draw_comic_badge_dot(
                    -r * 0.68,
                    -r * 1.44,
                    r,
                    lw,
                    p_env,
                    false,
                    ComicGlyph::Ellipsis,
                );
            }
        }
        HeadCaseId::Oracle => {
            let my = -r * 1.54;
            let mr = r * 0.48 * p_env;
            ctx.save();
            ctx.translate(0.0, my);
            ctx.rotate(g.time * 2.2);
            ctx.mul_alpha(p_env);
            ctx.fill_radial_glow(
                0.0,
                0.0,
                mr * 1.65,
                &[
                    (0.0, rgba(62, 232, 188, 0.45)),
                    (1.0, rgba(62, 232, 188, 0.0)),
                ],
            );
            let jade = rgb(0x1E, 0x9E, 0x82);
            ctx.stroke_circle(0.0, 0.0, mr, lw, jade);
            ctx.stroke_circle(0.0, 0.0, mr * 0.68, lw, jade);
            for k in 0..2 {
                ctx.save();
                ctx.rotate((k as f32) * PI * 0.25);
                ctx.stroke_rect(-mr * 0.66, -mr * 0.66, mr * 1.32, mr * 1.32, lw, jade);
                ctx.restore();
            }
            ctx.restore();
        }
        HeadCaseId::Diver => {
            for i in 0..3 {
                let rp = (p_t * 2.2 + (i as f32) * 0.33).rem_euclid(1.0);
                ctx.stroke_circle(
                    0.0,
                    -r * 0.26,
                    r * (0.75 + rp * 0.95),
                    lw * 1.05,
                    rgba(62, 168, 198, (1.0 - rp) * p_env * 0.72),
                );
            }
            let fx = lerp(-r * 1.55, r * 1.55, p_t);
            let fy = -r * 1.02 + (p_t * 14.0).sin() * r * 0.12;
            ctx.save();
            ctx.translate(fx, fy);
            ctx.mul_alpha(p_env);
            let fish_col = rgb(0xEE, 0x76, 0x32);
            ctx.stroke_and_fill_ellipse(
                0.0,
                0.0,
                r * 0.24,
                r * 0.13,
                0.0,
                Some(fish_col),
                lw * 0.8,
                ink(),
            );
            let mut tail = PathBuilder::new();
            tail.move_to(-r * 0.22, 0.0);
            tail.line_to(-r * 0.38, -r * 0.12);
            tail.line_to(-r * 0.38, r * 0.12);
            tail.close();
            if let Some(p) = tail.finish() {
                ctx.stroke_and_fill(&p, Some(fish_col), lw * 0.8, ink());
            }
            ctx.fill_circle(r * 0.12, -r * 0.02, r * 0.035, ink());
            ctx.restore();
        }
        HeadCaseId::Phantom => {
            if p_t < 0.34 {
                if show_bubbles {
                    ctx.draw_comic_badge_dot(
                        r * 0.55,
                        -r * 1.52,
                        r,
                        lw,
                        smoothstep(0.0, 0.1, p_t),
                        false,
                        ComicGlyph::Ellipsis,
                    );
                }
            } else {
                let bt = ((p_t - 0.24) / 0.65).clamp(0.0, 1.0);
                let ba = (bt * PI).sin();
                ctx.save();
                ctx.mul_alpha(ba);
                for i in 0..8 {
                    let fi = i as f32;
                    let ang = (fi / 8.0) * TAU + 0.4;
                    let dist = r * (0.25 + bt * 1.35);
                    let bx = ang.cos() * dist + bt * r * 0.45;
                    let by = -r * 0.35 + ang.sin() * dist * 0.72 - bt * r * 0.55;
                    let flap = (g.time * 28.0 + fi * 1.7).sin() * r * 0.08;
                    let mut moth = PathBuilder::new();
                    moth.move_to(bx, by);
                    moth.quad_to(bx - r * 0.12, by - r * 0.10 + flap, bx - r * 0.22, by + flap);
                    moth.quad_to(bx - r * 0.08, by + r * 0.05, bx, by + r * 0.04);
                    moth.quad_to(bx + r * 0.08, by + r * 0.05, bx + r * 0.22, by + flap);
                    moth.quad_to(bx + r * 0.12, by - r * 0.10 + flap, bx, by);
                    moth.close();
                    if let Some(p) = moth.finish() {
                        ctx.fill_path(&p, ink());
                    }
                }
                ctx.restore();
            }
        }
        HeadCaseId::Aviator => {
            let streak_col = rgba(214, 92, 48, 0.65 * p_env);
            let span = r * 2.8;
            for i in -2..=2 {
                let fi = i as f32;
                let lx = (g.time * r * 7.2 + fi * r * 0.95).rem_euclid(span) - r * 1.4;
                let ly = fi * r * 0.28 - r * 0.25;
                ctx.stroke_line(lx, ly, lx - r * 0.48, ly, lw * 1.1, streak_col);
            }
        }
        HeadCaseId::Alchemist => {
            for i in 0..5 {
                let ang = ((i as f32) / 5.0) * PI - PI;
                let col = if i % 2 == 1 {
                    rgba(122, 217, 138, p_env * 0.65)
                } else {
                    rgba(170, 114, 212, p_env * 0.58)
                };
                ctx.fill_circle(
                    ang.cos() * r * (0.55 + p_t * 0.45),
                    -r * 1.18 + ang.sin() * r * 0.35 - p_t * r * 0.38,
                    r * (0.18 + p_t * 0.12),
                    col,
                );
            }
            if show_bubbles {
                ctx.draw_comic_badge_dot(0.0, -r * 1.70, r, lw, p_env, true, ComicGlyph::Exclaim);
            }
        }
        HeadCaseId::Chef => {
            let arc = (p_t * PI).sin();
            ctx.save();
            ctx.translate(r * 0.84, r * 0.38 - arc * r * 1.78);
            ctx.rotate(p_t * PI * 2.5);
            ctx.mul_alpha(p_env);
            let mut bao = PathBuilder::new();
            bao.move_to(-r * 0.22, r * 0.08);
            bao.quad_to(-r * 0.20, -r * 0.16, 0.0, -r * 0.20);
            bao.quad_to(r * 0.20, -r * 0.16, r * 0.22, r * 0.08);
            bao.close();
            if let Some(p) = bao.finish() {
                ctx.stroke_and_fill(&p, Some(rgb(0xFA, 0xF6, 0xEC)), lw * 0.85, ink());
            }
            // Subtle steamed bun pinch pleat
            ctx.stroke_line(-r * 0.06, -r * 0.14, 0.0, -r * 0.18, lw * 0.55, ink());
            ctx.stroke_line(r * 0.06, -r * 0.14, 0.0, -r * 0.18, lw * 0.55, ink());
            ctx.restore();
            if show_bubbles {
                ctx.draw_comic_badge_dot(
                    -r * 0.18,
                    -r * 1.72,
                    r,
                    lw,
                    p_env,
                    false,
                    ComicGlyph::Exclaim,
                );
            }
        }
        HeadCaseId::Tiger => {
            ctx.stroke_circle(
                0.0,
                -r * 0.26,
                r * (0.85 + p_t * 0.95),
                lw * 2.2,
                rgba(92, 198, 240, (1.0 - p_t) * 0.82),
            );
            let impact = rgba(31, 27, 23, p_env * 0.78);
            for i in 0..8 {
                let a = ((i as f32) / 8.0) * TAU + 0.2;
                let (sa, ca) = a.sin_cos();
                ctx.stroke_line(
                    ca * r * 1.15,
                    -r * 0.26 + sa * r * 1.05,
                    ca * r * 1.48,
                    -r * 0.26 + sa * r * 1.35,
                    lw * 1.1,
                    impact,
                );
            }
        }
        HeadCaseId::Catbot => {
            ctx.save();
            ctx.mul_alpha(p_env);
            for sgn in [-1.0_f32, 1.0_f32] {
                let base_ang = if sgn > 0.0 { -0.85 } else { PI + 0.85 };
                for k in 0..3 {
                    let ang = base_ang + ((k as f32) - 1.0) * 0.36;
                    let (sa, ca) = ang.sin_cos();
                    let x0 = ca * r * 1.08;
                    let y0 = -r * 0.45 + sa * r * 0.92;
                    let mut zig = PathBuilder::new();
                    zig.move_to(x0, y0);
                    zig.line_to(x0 + ca * r * 0.18 + sa * r * 0.08, y0 + sa * r * 0.18 - ca * r * 0.08);
                    zig.line_to(x0 + ca * r * 0.36 - sa * r * 0.08, y0 + sa * r * 0.36 + ca * r * 0.08);
                    zig.line_to(x0 + ca * r * 0.52, y0 + sa * r * 0.52);
                    if let Some(p) = zig.finish() {
                        ctx.stroke_path(&p, lw * 1.15, ink());
                    }
                }
            }
            ctx.restore();
        }
        HeadCaseId::Turtle => {
            ctx.save();
            ctx.mul_alpha(p_env * 0.78);
            let mut hex = PathBuilder::new();
            for i in 0..6 {
                let a = ((i as f32) / 6.0) * TAU - PI / 6.0;
                let hx = a.cos() * r * 1.34;
                let hy = -r * 0.18 + a.sin() * r * 1.24;
                if i == 0 {
                    hex.move_to(hx, hy);
                } else {
                    hex.line_to(hx, hy);
                }
            }
            hex.close();
            if let Some(p) = hex.finish() {
                ctx.stroke_and_fill(
                    &p,
                    Some(rgba(72, 198, 174, 0.12)),
                    lw * 1.3,
                    rgb(0x3D, 0xA6, 0x94),
                );
            }
            ctx.restore();
        }
        HeadCaseId::Shaman => {
            ctx.save();
            ctx.mul_alpha(p_env);
            let pts: [(f32, f32); 5] = [
                (-0.78, -1.42),
                (-0.34, -1.70),
                (0.0, -1.56),
                (0.36, -1.72),
                (0.78, -1.42),
            ];
            let mut line = PathBuilder::new();
            for (i, &(px, py)) in pts.iter().enumerate() {
                if i == 0 {
                    line.move_to(px * r, py * r);
                } else {
                    line.line_to(px * r, py * r);
                }
            }
            if let Some(p) = line.finish() {
                ctx.stroke_path(&p, lw * 0.9, rgb(0xE8, 0xBE, 0x5A));
            }
            for &(px, py) in &pts {
                ctx.stroke_and_fill_circle(
                    px * r,
                    py * r,
                    r * 0.065,
                    Some(rgb(0xFF, 0xF9, 0xE2)),
                    lw * 0.65,
                    rgb(0xC6, 0x95, 0x32),
                );
            }
            ctx.restore();
        }
        HeadCaseId::Vinyl => {
            ctx.save();
            ctx.mul_alpha(p_env);
            for sgn in [-1.0_f32, 1.0_f32] {
                let (a0, a1) = if sgn > 0.0 {
                    (-0.75, 0.75)
                } else {
                    (PI - 0.75, PI + 0.75)
                };
                for i in 1..=3 {
                    let fi = i as f32;
                    let rr = r * (0.25 + fi * 0.18 + (g.time * 16.0 - fi).sin() * 0.06);
                    let col = if i % 2 == 1 {
                        rgb(0xD9, 0x4B, 0x72)
                    } else {
                        rgb(0xE8, 0x9B, 0x38)
                    };
                    ctx.stroke_arc(sgn * r * 0.96, -r * 0.28, rr, rr, 0.0, a0, a1, lw * 1.25, col);
                }
            }
            draw_vector_single_note(
                ctx,
                -r * 1.18,
                -r * (0.86 + (g.time * 9.0).sin() * 0.12),
                r,
                lw,
            );
            draw_vector_beamed_notes(
                ctx,
                r * 1.06,
                -r * (1.02 + (g.time * 8.0).cos() * 0.12),
                r,
                lw,
            );
            ctx.restore();
            if show_bubbles {
                ctx.draw_comic_badge_dot(0.0, -r * 1.62, r, lw, p_env, false, ComicGlyph::Exclaim);
            }
        }
        HeadCaseId::Glitch => {
            if show_bubbles {
                ctx.draw_comic_badge_dot(0.0, -r * 1.62, r, lw, p_env, true, ComicGlyph::Bars);
            }
            let slide = smoothstep(0.0, 0.22, p_t) * (1.0 - smoothstep(0.78, 1.0, p_t));
            ctx.save();
            ctx.translate(r * 0.86, r * 0.24 + (1.0 - slide) * r * 0.8);
            ctx.mul_alpha(slide);
            ctx.stroke_and_fill_round_rect(
                -r * 0.22,
                -r * 0.22,
                r * 0.42,
                r * 0.42,
                r * 0.06,
                Some(rgb(0xFA, 0xF5, 0xEB)),
                lw * 0.95,
                ink(),
            );
            ctx.stroke_and_fill_ellipse(
                -r * 0.01,
                -r * 0.20,
                r * 0.18,
                r * 0.05,
                0.0,
                Some(rgb(0x52, 0x34, 0x22)),
                lw * 0.7,
                ink(),
            );
            ctx.stroke_arc(
                r * 0.20,
                0.0,
                r * 0.12,
                r * 0.12,
                0.0,
                -FRAC_PI_2,
                FRAC_PI_2,
                lw * 0.95,
                ink(),
            );
            let steam = rgba(31, 27, 23, 0.48);
            let sway = (g.time * 6.0).sin() * 0.06;
            for sx in [-0.08_f32, 0.08_f32] {
                ctx.stroke_quad(
                    sx * r,
                    -r * 0.28,
                    (sx + sway) * r,
                    -r * 0.46,
                    sx * r,
                    -r * 0.62,
                    lw * 0.75,
                    steam,
                );
            }
            ctx.restore();
        }
        _ => {}
    }
    ctx.restore();
}

/// Pure-vector ink eighth note (`♪`) for Vinyl's power animation.
fn draw_vector_single_note(ctx: &mut DrawCtx, x: f32, y: f32, r: f32, lw: f32) {
    ctx.fill_ellipse(x, y, r * 0.075, r * 0.052, -0.35, ink());
    ctx.stroke_line(x + r * 0.06, y, x + r * 0.06, y - r * 0.28, lw * 0.95, ink());
    ctx.stroke_quad(
        x + r * 0.06,
        y - r * 0.28,
        x + r * 0.18,
        y - r * 0.24,
        x + r * 0.14,
        y - r * 0.12,
        lw * 0.95,
        ink(),
    );
}

/// Pure-vector ink beamed eighth notes (`♫`) for Vinyl's power animation.
fn draw_vector_beamed_notes(ctx: &mut DrawCtx, x: f32, y: f32, r: f32, lw: f32) {
    let x1 = x + r * 0.18;
    let y1 = y - r * 0.04;
    ctx.fill_ellipse(x, y, r * 0.07, r * 0.048, -0.35, ink());
    ctx.fill_ellipse(x1, y1, r * 0.07, r * 0.048, -0.35, ink());
    ctx.stroke_line(x + r * 0.055, y, x + r * 0.055, y - r * 0.26, lw * 0.9, ink());
    ctx.stroke_line(x1 + r * 0.055, y1, x1 + r * 0.055, y1 - r * 0.26, lw * 0.9, ink());
    ctx.stroke_line(
        x + r * 0.055,
        y - r * 0.26,
        x1 + r * 0.055,
        y1 - r * 0.26,
        lw * 1.7,
        ink(),
    );
}
