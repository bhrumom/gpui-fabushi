//! Front-facing `tiny-skia` 2.5D enclosed helmet windows, Oracle forehead third eye,
//! facial hair, eyewear, and front headwear for all 18 Fabushi Crew &《山海经》characters.

use std::f32::consts::{PI, TAU};

use fabushi_ui_specs::avatar::head_cases::{HeadCaseId, HeadCaseSpec};
use tiny_skia::{Color, FillRule, PathBuilder};

use super::canvas::{
    DrawCtx, HalftoneKind, ellipse_path, ink, lerp, push_arc, rgb, rgb_arr, rgba,
};
use super::crew_chars::draw_shaman_antler;
use super::face_base::BustGeom;

/// Layer D: Enclosed helmet windows for Astro (sliding visor + blinking antenna) and Diver.
pub(super) fn draw_crew_helmet_window(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    let (r, lw, rx, ry) = (g.r, g.lw, g.rx, g.ry);
    match spec.id {
        HeadCaseId::Astro => {
            let vc = g.proj(0.0, -0.02, 0.96);
            let v_rx = rx * 0.70 * (0.46 + vc.sx * 0.54).clamp(0.34, 1.0);
            let v_ry = ry * 0.56;
            let visor_lift = g.p_env;

            if let Some(visor_oval) = ellipse_path(vc.x, vc.y, v_rx, v_ry, 0.0) {
                ctx.save();
                ctx.stroke_and_fill(&visor_oval, Some(rgb(0xDF, 0xC4, 0xA9)), lw * 0.9, ink());
                ctx.clip_path(&visor_oval, FillRule::Winding);
                ctx.fill_halftone_clipped(HalftoneKind::Light, 1.0);

                for sgn in [-1.0_f32, 1.0_f32] {
                    let ep = g.proj(sgn * 0.28, -0.06, 0.92);
                    if ep.z > 0.1 {
                        ctx.stroke_and_fill_ellipse(
                            ep.x, ep.y, r * 0.095 * ep.sx, r * 0.105, 0.0,
                            Some(rgb(0xFA, 0xF7, 0xF0)), lw * 0.75, ink(),
                        );
                        ctx.fill_circle(ep.x + g.yaw * r * 0.03, ep.y + g.pitch * r * 0.02, r * 0.042, ink());
                    }
                }

                let mp = g.proj(0.0, 0.26, 0.92);
                if visor_lift > 0.25 {
                    ctx.stroke_and_fill_ellipse(
                        mp.x, mp.y, r * 0.085 * mp.sx, r * 0.105, 0.0,
                        Some(rgb(0x3A, 0x23, 0x1E)), lw * 0.75, ink(),
                    );
                } else {
                    ctx.stroke_arc(mp.x, mp.y - r * 0.04, r * 0.11, r * 0.11, 0.0, 0.2, PI - 0.2, lw * 0.8, ink());
                }

                let lift_y = -visor_lift * v_ry * 1.75;
                if let Some(shield) = ellipse_path(vc.x, vc.y + lift_y, v_rx * 1.05, v_ry * 1.05, 0.0) {
                    ctx.fill_linear_gradient_path(
                        &shield,
                        vc.x - v_rx, vc.y + lift_y - v_ry, vc.x + v_rx, vc.y + lift_y + v_ry,
                        &[
                            (0.0, rgb(0x3C, 0x46, 0x52)),
                            (0.45, rgb(0x59, 0x6A, 0x76)),
                            (1.0, rgb(0x26, 0x2C, 0x34)),
                        ],
                    );
                    ctx.apply_halftone_clipped(&shield, FillRule::Winding, HalftoneKind::White, 0.22);
                }
                ctx.stroke_line(
                    vc.x - v_rx * 0.55, vc.y + lift_y - v_ry * 0.28,
                    vc.x - v_rx * 0.15, vc.y + lift_y - v_ry * 0.62,
                    lw * 1.4, rgba(255, 250, 238, 0.75),
                );
                ctx.restore();
                ctx.stroke_path(&visor_oval, lw, ink());
            }

            let ant = g.proj(-1.28, -0.18, 1.06);
            if ant.z > -0.65 {
                ctx.stroke_line(ant.x, ant.y + r * 0.14, ant.x - r * 0.08, ant.y - r * 0.62, lw, ink());
                let blink_red = (g.time * 4.5 + g.phase).sin() > 0.2 || g.p_env > 0.1;
                let bulb_col = if blink_red { rgb(0xE6, 0x46, 0x38) } else { rgb(0x7D, 0x35, 0x2E) };
                ctx.stroke_and_fill_circle(
                    ant.x - r * 0.08, ant.y - r * 0.65, r * 0.072, Some(bulb_col), lw * 0.75, ink(),
                );
            }
        }
        HeadCaseId::Diver => {
            let pc = g.proj(0.0, 0.02, 0.98);
            let p_rx = rx * 0.54 * (0.45 + pc.sx * 0.55).clamp(0.35, 1.0);
            let p_ry = ry * 0.54;
            ctx.stroke_and_fill_ellipse(
                pc.x, pc.y, p_rx * 1.18, p_ry * 1.18, 0.0, Some(rgb(0xD0, 0x9C, 0x5A)), lw, ink(),
            );
            ctx.stroke_and_fill_ellipse(
                pc.x, pc.y, p_rx, p_ry, 0.0, Some(rgb(0x1E, 0x3A, 0x40)), lw * 0.9, ink(),
            );
            for sgn in [-1.0_f32, 1.0_f32] {
                let ep = g.proj(sgn * 0.22, 0.0, 0.96);
                if ep.z > 0.15 {
                    let eye_col = if g.p_env > 0.1 { rgb(0x7C, 0xFF, 0xEE) } else { rgb(0xEB, 0xF4, 0xE2) };
                    let eh = if g.eyes_closed { r * 0.016 } else { r * 0.078 };
                    ctx.fill_ellipse(ep.x, ep.y, r * 0.078 * ep.sx, eh, 0.0, eye_col);
                    if !g.eyes_closed {
                        ctx.fill_circle(ep.x + g.yaw * r * 0.03, ep.y + g.pitch * r * 0.02, r * 0.036, ink());
                    }
                }
            }
            let brass = rgb(0xD0, 0x9C, 0x5A);
            ctx.stroke_line(pc.x - p_rx, pc.y, pc.x + p_rx, pc.y, lw * 1.3, brass);
            ctx.stroke_line(pc.x, pc.y - p_ry, pc.x, pc.y + p_ry, lw * 1.3, brass);
            ctx.stroke_ellipse(pc.x, pc.y, p_rx, p_ry, 0.0, lw * 0.72, ink());

            let top_v = g.proj(0.0, -1.04, 1.0);
            ctx.stroke_and_fill_round_rect(
                top_v.x - r * 0.18, top_v.y - r * 0.12, r * 0.36, r * 0.16, r * 0.05,
                Some(rgb(0x9E, 0x6A, 0x3A)), lw * 0.85, ink(),
            );
        }
        _ => {}
    }
}

/// Layer E: Oracle's jade third eye, Crew facial hair (beards, mustaches, cig, leaf, whiskers) & eyewear.
pub(super) fn draw_crew_facial_hair_and_eyewear(
    ctx: &mut DrawCtx,
    spec: &HeadCaseSpec,
    g: &BustGeom,
) {
    let (r, lw) = (g.r, g.lw);

    // Oracle forehead jade third eye (天眼)
    if spec.id == HeadCaseId::Oracle {
        let te = g.proj(0.0, -0.34, 1.02);
        if te.z > 0.2 {
            let te_col = if g.p_env > 0.1 { rgb(0x6C, 0xFF, 0xCE) } else { rgb(0x4E, 0x9A, 0x80) };
            ctx.stroke_and_fill_ellipse(
                te.x, te.y, r * 0.055 * te.sx, r * 0.088, 0.0, Some(te_col), lw * 0.65, ink(),
            );
        }
    }

    match spec.id {
        HeadCaseId::Turtle => {
            let bd = g.proj(0.0, 0.62, 1.04);
            if bd.z > 0.05 {
                let sway = (g.time * 1.8 + g.phase).sin() * r * 0.045;
                let mut pb = PathBuilder::new();
                pb.move_to(bd.x - r * 0.30 * bd.sx, bd.y - r * 0.10);
                pb.quad_to(bd.x - r * 0.24 * bd.sx, bd.y + r * 0.42, bd.x + sway, bd.y + r * 0.66);
                pb.quad_to(bd.x + r * 0.24 * bd.sx, bd.y + r * 0.42, bd.x + r * 0.30 * bd.sx, bd.y - r * 0.10);
                pb.close();
                if let Some(p) = pb.finish() {
                    ctx.stroke_and_fill(&p, Some(rgb(0xEC, 0xE7, 0xDC)), lw * 0.9, ink());
                }
                let strand = rgba(31, 27, 23, 0.34);
                ctx.stroke_line(bd.x - r * 0.08 * bd.sx, bd.y + r * 0.05, bd.x - r * 0.04 + sway * 0.6, bd.y + r * 0.46, lw * 0.62, strand);
                ctx.stroke_line(bd.x + r * 0.08 * bd.sx, bd.y + r * 0.05, bd.x + r * 0.05 + sway * 0.6, bd.y + r * 0.44, lw * 0.62, strand);
            }
        }
        HeadCaseId::Noir => {
            let mst = g.proj(0.0, 0.34, 1.03);
            if mst.z > 0.1 {
                ctx.stroke_quad(
                    mst.x - r * 0.21 * mst.sx, mst.y + r * 0.02,
                    mst.x, mst.y - r * 0.04,
                    mst.x + r * 0.21 * mst.sx, mst.y + r * 0.02,
                    lw * 1.45, rgb_arr(spec.hair_rgb),
                );
            }
            let cig = g.proj(0.24, 0.46, 1.04);
            if cig.z > 0.1 {
                let tip_x = cig.x + r * 0.36 * (0.4 + 0.6 * cig.sx);
                let tip_y = cig.y + r * 0.08;
                ctx.stroke_line(cig.x, cig.y, tip_x, tip_y, lw * 2.2, rgb(0x6E, 0x4C, 0x36));
                ctx.stroke_line(cig.x, cig.y, tip_x, tip_y, lw * 0.7, ink());
                ctx.fill_circle(tip_x, tip_y, r * 0.04, rgb(0xE8, 0x65, 0x32));
            }
        }
        HeadCaseId::Chef => {
            let mst = g.proj(0.0, 0.33, 1.05);
            if mst.z > 0.05 {
                let tw = (g.time * 5.0 + g.phase).sin() * 0.03;
                for sgn in [-1.0_f32, 1.0_f32] {
                    let mut pb = PathBuilder::new();
                    pb.move_to(mst.x, mst.y);
                    pb.cubic_to(
                        mst.x + sgn * r * 0.18 * mst.sx, mst.y - r * 0.07,
                        mst.x + sgn * r * 0.38 * mst.sx, mst.y + r * (0.12 + tw),
                        mst.x + sgn * r * 0.44 * mst.sx, mst.y - r * (0.04 - tw),
                    );
                    pb.quad_to(mst.x + sgn * r * 0.24 * mst.sx, mst.y + r * 0.14, mst.x, mst.y + r * 0.07);
                    pb.close();
                    if let Some(p) = pb.finish() {
                        ctx.stroke_and_fill(&p, Some(rgb(0x3A, 0x2B, 0x22)), lw * 0.85, ink());
                    }
                }
            }
        }
        HeadCaseId::Oracle => {
            let gt = g.proj(0.0, 0.68, 1.03);
            if gt.z > 0.1 {
                let mut pb = PathBuilder::new();
                pb.move_to(gt.x - r * 0.13 * gt.sx, gt.y - r * 0.04);
                pb.quad_to(gt.x, gt.y + r * 0.25, gt.x + r * 0.13 * gt.sx, gt.y - r * 0.04);
                pb.close();
                if let Some(p) = pb.finish() {
                    ctx.stroke_and_fill(&p, Some(rgb(0x2C, 0x29, 0x2E)), lw * 0.8, ink());
                }
            }
        }
        HeadCaseId::Ronin => {
            let lf = g.proj(0.24, 0.47, 1.04);
            if lf.z > 0.1 {
                let bob = (g.time * 3.1 + g.phase).sin() * 0.08;
                ctx.save();
                ctx.translate(lf.x, lf.y);
                ctx.rotate(0.22 + bob);
                let mut pb = PathBuilder::new();
                pb.move_to(0.0, 0.0);
                pb.quad_to(r * 0.22, -r * 0.09, r * 0.44, r * 0.02);
                pb.quad_to(r * 0.22, r * 0.09, 0.0, 0.0);
                pb.close();
                if let Some(p) = pb.finish() {
                    ctx.stroke_and_fill(&p, Some(rgb(0x5D, 0x8E, 0x58)), lw * 0.8, ink());
                }
                ctx.restore();
            }
        }
        HeadCaseId::Catbot => {
            for sgn in [-1.0_f32, 1.0_f32] {
                let wb = g.proj(sgn * 0.44, 0.28, 1.02);
                if wb.z < -0.15 {
                    continue;
                }
                let len = r * 0.56 * (0.45 + wb.sx * 0.55).clamp(0.35, 1.0);
                for dy in [-0.08_f32, 0.0, 0.09] {
                    ctx.stroke_quad(
                        wb.x, wb.y + dy * r,
                        wb.x + sgn * len * 0.5, wb.y + dy * r * 1.15 - r * 0.02,
                        wb.x + sgn * len, wb.y + dy * r * 1.55,
                        lw * 0.8, ink(),
                    );
                }
            }
        }
        _ => {}
    }

    // Eyewear
    match spec.id {
        HeadCaseId::Botanist | HeadCaseId::Oracle => {
            let is_oracle = spec.id == HeadCaseId::Oracle;
            let frame_col = if is_oracle { rgb(0xC9, 0xA0, 0x44) } else { rgb(0x43, 0x2D, 0x1E) };
            let (l_eye, r_eye) = (g.proj(-0.32, -0.04, 1.05), g.proj(0.32, -0.04, 1.05));
            let rad = r * if is_oracle { 0.18 } else { 0.21 };
            let frame_w = lw * if is_oracle { 1.0 } else { 1.35 };
            let tint = rgba(255, 252, 240, 0.16);
            for ep in [l_eye, r_eye] {
                if ep.z > 0.05 {
                    ctx.stroke_and_fill_ellipse(
                        ep.x, ep.y, rad * ep.sx, rad, 0.0, Some(tint), frame_w, frame_col,
                    );
                }
            }
            if l_eye.z > 0.05 && r_eye.z > 0.05 {
                ctx.stroke_quad(
                    l_eye.x + rad * l_eye.sx, l_eye.y,
                    (l_eye.x + r_eye.x) * 0.5, l_eye.y - r * 0.04,
                    r_eye.x - rad * r_eye.sx, r_eye.y,
                    frame_w, frame_col,
                );
            }
        }
        HeadCaseId::Alchemist => {
            let re = g.proj(0.32, -0.04, 1.08);
            if re.z > 0.08 {
                ctx.stroke_and_fill_ellipse(
                    re.x, re.y, r * 0.26 * re.sx, r * 0.26, 0.0,
                    Some(rgba(134, 232, 186, 0.26)), lw * 2.1, rgb(0xB8, 0x89, 0x3D),
                );
                ctx.stroke_ellipse(re.x, re.y, r * 0.26 * re.sx, r * 0.26, 0.0, lw * 0.75, ink());
                ctx.stroke_and_fill_circle(
                    re.x + r * 0.26 * re.sx, re.y - r * 0.08, r * 0.055,
                    Some(rgb(0xC9, 0x9B, 0x44)), lw * 0.7, ink(),
                );
            }
        }
        HeadCaseId::Vinyl => {
            let (l_e, r_e) = (g.proj(-0.34, -0.04, 1.07), g.proj(0.34, -0.04, 1.07));
            let glare = if g.p_env > 0.1 { rgb(0xF7, 0x9D, 0x42) } else { rgba(255, 250, 240, 0.48) };
            for ep in [l_e, r_e] {
                if ep.z < 0.05 {
                    continue;
                }
                let (sw, sh) = (r * 0.34 * ep.sx, r * 0.19);
                ctx.stroke_and_fill_round_rect(
                    ep.x - sw * 0.5, ep.y - sh * 0.5, sw, sh, r * 0.045,
                    Some(rgb(0x1E, 0x1D, 0x21)), lw * 0.9, ink(),
                );
                ctx.stroke_line(ep.x - sw * 0.30, ep.y + sh * 0.28, ep.x + sw * 0.15, ep.y - sh * 0.30, lw * 1.1, glare);
            }
            if l_e.z > 0.05 && r_e.z > 0.05 {
                ctx.stroke_line(l_e.x, l_e.y - r * 0.04, r_e.x, r_e.y - r * 0.04, lw * 1.2, ink());
            }
        }
        _ => {}
    }
}

/// Layer F: Crew front hair, hats, masks, horns, ears, goggles, headbands, and near antler.
pub(super) fn draw_crew_front_headwear(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    let (r, lw, rx, ry, head_cy, yaw) = (g.r, g.lw, g.rx, g.ry, g.head_cy, g.yaw);
    match spec.id {
        HeadCaseId::Noir => {
            let hc = g.proj(0.0, -0.68, 1.02);
            ctx.save();
            ctx.translate(hc.x * 0.44, hc.y);
            ctx.rotate(-0.08 + yaw * 0.08);
            ctx.stroke_and_fill_ellipse(0.0, r * 0.08, rx * 1.48, r * 0.25, 0.0, Some(rgb(0x3F, 0x3B, 0x36)), lw, ink());
            let mut crown = PathBuilder::new();
            crown.move_to(-rx * 0.88, r * 0.04);
            crown.quad_to(-rx * 0.78, -r * 0.76, -rx * 0.25, -r * 0.72);
            crown.quad_to(0.0, -r * 0.60, rx * 0.25, -r * 0.72);
            crown.quad_to(rx * 0.78, -r * 0.76, rx * 0.88, r * 0.04);
            crown.close();
            if let Some(p) = crown.finish() {
                ctx.stroke_and_fill(&p, Some(rgb(0x4A, 0x45, 0x3F)), lw, ink());
            }
            let mut band = PathBuilder::new();
            band.move_to(-rx * 0.86, -r * 0.04);
            band.quad_to(0.0, r * 0.12, rx * 0.86, -r * 0.04);
            band.line_to(rx * 0.88, r * 0.08);
            band.quad_to(0.0, r * 0.24, -rx * 0.88, r * 0.08);
            band.close();
            if let Some(p) = band.finish() {
                ctx.stroke_and_fill(&p, Some(rgb(0x8C, 0x7A, 0x62)), lw * 0.8, ink());
            }
            ctx.restore();
        }
        HeadCaseId::Chef => {
            let wob = -yaw * 0.032 + (g.time * 2.5 + g.phase).sin() * 0.028;
            ctx.save();
            ctx.translate(yaw.sin() * r * 0.08, head_cy - ry * 0.70);
            ctx.rotate(wob);
            let mut pb = PathBuilder::new();
            pb.move_to(-rx * 0.78, 0.0);
            pb.cubic_to(-rx * 1.22, -r * 0.45, -rx * 0.85, -r * 1.05, -rx * 0.26, -r * 0.88);
            pb.cubic_to(-rx * 0.05, -r * 1.18, rx * 0.48, -r * 1.14, rx * 0.56, -r * 0.82);
            pb.cubic_to(rx * 1.12, -r * 0.90, rx * 1.16, -r * 0.36, rx * 0.78, 0.0);
            pb.close();
            if let Some(toque) = pb.finish() {
                ctx.fill_path(&toque, rgb(0xF4, 0xF0, 0xE8));
                ctx.apply_halftone_clipped(&toque, FillRule::Winding, HalftoneKind::Light, 1.0);
                ctx.stroke_path(&toque, lw, ink());
            }
            ctx.stroke_and_fill_round_rect(
                -rx * 0.82, -r * 0.10, rx * 1.64, r * 0.27, r * 0.06,
                Some(rgb(0xED, 0xE7, 0xDC)), lw, ink(),
            );
            ctx.restore();
        }
        HeadCaseId::Botanist => {
            let sway = (g.time * 2.6 + g.phase).sin() * 0.14 - yaw * 0.025;
            draw_botanist_twig(ctx, g, -0.28, r * 0.48, -0.22 + sway, rgb(0xE8, 0x73, 0x6A));
            draw_botanist_twig(ctx, g, 0.24, r * 0.56, 0.18 + sway, rgb(0xF5, 0xC4, 0x52));
            if g.p_env > 0.05 {
                draw_botanist_twig(ctx, g, 0.0, r * 0.66 * g.p_env, -0.04 + sway, rgb(0xE8, 0x9A, 0xB8));
                draw_botanist_twig(ctx, g, -0.55, r * 0.44 * g.p_env, -0.45 + sway, rgb(0x8A, 0xD0, 0xE8));
                draw_botanist_twig(ctx, g, 0.55, r * 0.46 * g.p_env, 0.44 + sway, rgb(0xF2, 0x9A, 0x63));
            }
        }
        HeadCaseId::Kitsune => {
            let lift_y = -g.kitsune_mask_lift * r * 0.34;
            if g.kitsune_mask_lift > 0.25 {
                let mut bangs = PathBuilder::new();
                bangs.move_to(-rx * 0.94, head_cy - ry * 0.24);
                bangs.quad_to(0.0, head_cy - ry * 1.08, rx * 0.94, head_cy - ry * 0.24);
                bangs.quad_to(0.0, head_cy - ry * 0.58, -rx * 0.94, head_cy - ry * 0.24);
                bangs.close();
                if let Some(p) = bangs.finish() {
                    ctx.stroke_and_fill(&p, Some(rgb_arr(spec.hair_rgb)), lw, ink());
                }
            }
            for sgn in [-1.0_f32, 1.0_f32] {
                let eb = g.proj(sgn * 0.58, -0.78, 1.0);
                ctx.save();
                ctx.translate(eb.x, eb.y + lift_y);
                ctx.rotate(sgn * 0.24 + yaw * 0.14);
                let mut ear = PathBuilder::new();
                ear.move_to(-r * 0.22 * eb.sx, r * 0.10);
                ear.line_to(sgn * r * 0.06, -r * 0.56);
                ear.line_to(r * 0.22 * eb.sx, r * 0.10);
                ear.close();
                if let Some(p) = ear.finish() {
                    ctx.stroke_and_fill(&p, Some(rgb(0xF2, 0xEC, 0xE2)), lw, ink());
                }
                let mut inner = PathBuilder::new();
                inner.move_to(-r * 0.11 * eb.sx, r * 0.04);
                inner.line_to(sgn * r * 0.04, -r * 0.36);
                inner.line_to(r * 0.11 * eb.sx, r * 0.04);
                inner.close();
                if let Some(p) = inner.finish() {
                    ctx.fill_path(&p, rgb(0xC4, 0x3B, 0x32));
                }
                ctx.restore();
            }
            if g.kitsune_mask_lift > 0.12 {
                let mc = g.proj(0.0, -0.60, 1.06);
                ctx.save();
                ctx.translate(mc.x, mc.y + lift_y * 0.55);
                let mut mask = PathBuilder::new();
                push_arc(&mut mask, 0.0, 0.0, rx * 0.88, ry * 0.34, 0.0, PI * 0.95, PI * 2.05, true);
                mask.close();
                if let Some(p) = mask.finish() {
                    ctx.stroke_and_fill(&p, Some(rgb(0xF2, 0xEC, 0xE2)), lw * 0.95, ink());
                }
                ctx.stroke_and_fill_circle(0.0, -r * 0.14, r * 0.06, Some(rgb(0xC4, 0x3B, 0x32)), lw * 0.5, ink());
                ctx.restore();
            }
        }
        HeadCaseId::Ronin => {
            let hr = g.proj(0.0, -0.78, 1.02);
            let mut pb = PathBuilder::new();
            pb.move_to(-rx * 0.98, head_cy - ry * 0.22);
            pb.quad_to(-rx * 0.72, head_cy - ry * 1.15, hr.x, head_cy - ry * 1.08);
            pb.quad_to(rx * 0.72, head_cy - ry * 1.15, rx * 0.98, head_cy - ry * 0.22);
            pb.line_to(rx * 0.62, head_cy - ry * 0.52);
            pb.line_to(hr.x + r * 0.16, head_cy - ry * 0.30);
            pb.line_to(hr.x - r * 0.16, head_cy - ry * 0.58);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb_arr(spec.hair_rgb)), lw, ink());
            }
            let horn_col = if g.p_env > 0.1 { rgb(0x7C, 0xF5, 0xE2) } else { rgb(0x4B, 0xA4, 0x9B) };
            for sgn in [-1.0_f32, 1.0_f32] {
                let hb = g.proj(sgn * 0.48, -0.80, 1.04);
                let mut hpb = PathBuilder::new();
                hpb.move_to(hb.x, hb.y + r * 0.04);
                hpb.quad_to(hb.x + sgn * r * 0.22, hb.y - r * 0.24, hb.x + sgn * r * 0.38, hb.y - r * 0.58);
                hpb.move_to(hb.x + sgn * r * 0.22, hb.y - r * 0.26);
                hpb.line_to(hb.x + sgn * r * 0.44, hb.y - r * 0.24);
                if let Some(hp) = hpb.finish() {
                    ctx.stroke_path(&hp, lw * 3.1, ink());
                    ctx.stroke_path(&hp, lw * 1.6, horn_col);
                }
            }
        }
        HeadCaseId::Oracle => {
            let mut pb = PathBuilder::new();
            pb.move_to(-rx * 0.98, head_cy - ry * 0.12);
            pb.cubic_to(-rx * 1.04, head_cy - ry * 1.05, -rx * 0.20, head_cy - ry * 1.24, yaw.sin() * r * 0.15, head_cy - ry * 1.06);
            pb.cubic_to(rx * 0.55, head_cy - ry * 1.20, rx * 1.04, head_cy - ry * 0.95, rx * 0.98, head_cy - ry * 0.12);
            pb.quad_to(rx * 0.64, head_cy - ry * 0.68, yaw.sin() * r * 0.24, head_cy - ry * 0.64);
            pb.quad_to(-rx * 0.64, head_cy - ry * 0.68, -rx * 0.98, head_cy - ry * 0.12);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb_arr(spec.hair_rgb)), lw, ink());
            }
            for sgn in [-1.0_f32, 1.0_f32] {
                let tp = g.proj(sgn * 0.92, -0.26, 1.0);
                if tp.z > -0.3 {
                    ctx.stroke_line(tp.x, tp.y + r * 0.14, tp.x, tp.y - r * 0.14, lw * 1.8, rgb(0xDD, 0xD9, 0xD0));
                }
            }
        }
        HeadCaseId::Phantom => {
            for sgn in [-1.0_f32, 1.0_f32] {
                let eb = g.proj(sgn * 0.64, -0.78, 1.0);
                let mut pb = PathBuilder::new();
                pb.move_to(eb.x - sgn * r * 0.16 * eb.sx, eb.y + r * 0.12);
                pb.quad_to(eb.x + sgn * r * 0.18, eb.y - r * 0.28, eb.x + sgn * r * 0.42, eb.y - r * 0.42);
                pb.quad_to(eb.x + sgn * r * 0.22, eb.y - r * 0.04, eb.x + sgn * r * 0.18 * eb.sx, eb.y + r * 0.16);
                pb.close();
                if let Some(p) = pb.finish() {
                    ctx.stroke_and_fill(&p, Some(rgb(0x26, 0x28, 0x2E)), lw, ink());
                }
            }
        }
        HeadCaseId::Aviator => {
            let mut cap = PathBuilder::new();
            push_arc(&mut cap, 0.0, head_cy - ry * 0.05, rx * 1.04, rx * 1.04, 0.0, PI * 0.96, PI * 2.04, true);
            cap.line_to(rx * 0.98, head_cy + ry * 0.44);
            cap.quad_to(rx * 0.72, head_cy - ry * 0.36, 0.0, head_cy - ry * 0.46);
            cap.quad_to(-rx * 0.72, head_cy - ry * 0.36, -rx * 0.98, head_cy + ry * 0.44);
            cap.close();
            if let Some(p) = cap.finish() {
                ctx.stroke_and_fill(&p, Some(rgb(0x6D, 0x47, 0x31)), lw, ink());
            }
            let ft = g.proj(-0.28, -0.44, 1.02);
            let mut tuft = PathBuilder::new();
            tuft.move_to(ft.x - r * 0.16, ft.y - r * 0.04);
            tuft.quad_to(ft.x + r * 0.08, ft.y + r * 0.16, ft.x + r * 0.26, ft.y - r * 0.02);
            tuft.close();
            if let Some(p) = tuft.finish() {
                ctx.stroke_and_fill(&p, Some(rgb(0x4A, 0x2C, 0x1D)), lw * 0.8, ink());
            }
            let gog_lat = lerp(-0.56, -0.04, g.p_env);
            let lens_col = if g.p_env > 0.2 { rgb(0x78, 0xD4, 0xDC) } else { rgb(0x4E, 0x6B, 0x72) };
            for gp in [g.proj(-0.34, gog_lat, 1.08), g.proj(0.34, gog_lat, 1.08)] {
                if gp.z < 0.02 {
                    continue;
                }
                ctx.stroke_and_fill_ellipse(
                    gp.x, gp.y, r * 0.24 * gp.sx, r * 0.185, 0.0, Some(rgb(0xC9, 0x9B, 0x44)), lw, ink(),
                );
                ctx.stroke_and_fill_ellipse(
                    gp.x, gp.y, r * 0.165 * gp.sx, r * 0.115, 0.0, Some(lens_col), lw * 0.75, ink(),
                );
            }
        }
        HeadCaseId::Alchemist => {
            let boost = 1.0 + g.p_env * 0.36;
            let sx = yaw.sin() * r * 0.14;
            let mut pb = PathBuilder::new();
            pb.move_to(-rx * 0.98, head_cy - ry * 0.20);
            pb.cubic_to(-rx * 1.32, head_cy - ry * 0.65, -rx * 0.96, head_cy - ry * 1.18 * boost, -rx * 0.44 + sx, head_cy - ry * 1.02);
            pb.cubic_to(-rx * 0.34 + sx, head_cy - ry * 1.48 * boost, rx * 0.18 + sx, head_cy - ry * 1.44 * boost, rx * 0.24 + sx, head_cy - ry * 1.02);
            pb.cubic_to(rx * 0.76 + sx, head_cy - ry * 1.32 * boost, rx * 1.24, head_cy - ry * 0.82, rx * 0.98, head_cy - ry * 0.20);
            pb.quad_to(rx * 0.56, head_cy - ry * 0.62, sx * 0.6, head_cy - ry * 0.56);
            pb.quad_to(-rx * 0.56, head_cy - ry * 0.62, -rx * 0.98, head_cy - ry * 0.20);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb_arr(spec.hair_rgb)), lw, ink());
            }
        }
        HeadCaseId::Tiger => {
            let sx = yaw.sin() * r * 0.12;
            let mut mane = PathBuilder::new();
            mane.move_to(-rx * 0.96, head_cy - ry * 0.42);
            mane.quad_to(-rx * 0.94, head_cy - ry * 1.08, -rx * 0.48 + sx, head_cy - ry * 1.24);
            mane.quad_to(-rx * 0.22 + sx, head_cy - ry * 1.02, rx * 0.04 + sx, head_cy - ry * 1.34);
            mane.quad_to(rx * 0.32 + sx, head_cy - ry * 1.04, rx * 0.66 + sx, head_cy - ry * 1.18);
            mane.quad_to(rx * 0.96, head_cy - ry * 0.94, rx * 0.96, head_cy - ry * 0.42);
            mane.close();
            if let Some(p) = mane.finish() {
                ctx.stroke_and_fill(&p, Some(rgb_arr(spec.hair_rgb)), lw, ink());
            }
            let (hb_l, hb_m, hb_r) = (g.proj(-1.05, -0.44, 1.03), g.proj(0.0, -0.44, 1.04), g.proj(1.05, -0.44, 1.03));
            let mut band = PathBuilder::new();
            band.move_to(hb_l.x, hb_l.y - r * 0.105);
            band.quad_to(hb_m.x, hb_m.y - r * 0.095, hb_r.x, hb_r.y - r * 0.105);
            band.line_to(hb_r.x, hb_r.y + r * 0.105);
            band.quad_to(hb_m.x, hb_m.y + r * 0.115, hb_l.x, hb_l.y + r * 0.105);
            band.close();
            if let Some(p) = band.finish() {
                ctx.stroke_and_fill(&p, Some(rgb(0xEF, 0xEA, 0xE0)), lw, ink());
            }
            if hb_m.z > 0.2 {
                let mut wang = PathBuilder::new();
                wang.move_to(hb_m.x - r * 0.11 * hb_m.sx, hb_m.y - r * 0.048);
                wang.line_to(hb_m.x + r * 0.11 * hb_m.sx, hb_m.y - r * 0.048);
                wang.move_to(hb_m.x - r * 0.09 * hb_m.sx, hb_m.y);
                wang.line_to(hb_m.x + r * 0.09 * hb_m.sx, hb_m.y);
                wang.move_to(hb_m.x - r * 0.11 * hb_m.sx, hb_m.y + r * 0.048);
                wang.line_to(hb_m.x + r * 0.11 * hb_m.sx, hb_m.y + r * 0.048);
                wang.move_to(hb_m.x, hb_m.y - r * 0.048);
                wang.line_to(hb_m.x, hb_m.y + r * 0.048);
                if let Some(p) = wang.finish() {
                    ctx.stroke_path(&p, lw * 0.85, ink());
                }
            }
        }
        HeadCaseId::Catbot => {
            let ear_flick = if (g.time * 2.1 + g.phase).sin() > 0.92 { 0.26_f32 } else { 0.0_f32 };
            for sgn in [-1.0_f32, 1.0_f32] {
                let eb = g.proj(sgn * 0.62, -0.70, 1.0);
                ctx.save();
                ctx.translate(eb.x, eb.y);
                ctx.rotate(sgn * 0.24 + if sgn > 0.0 { ear_flick } else { 0.0 });
                let mut ear = PathBuilder::new();
                ear.move_to(-r * 0.24 * eb.sx, r * 0.12);
                ear.line_to(sgn * r * 0.04, -r * 0.48);
                ear.line_to(r * 0.24 * eb.sx, r * 0.12);
                ear.close();
                if let Some(p) = ear.finish() {
                    ctx.stroke_and_fill(&p, Some(rgb(0x27, 0x26, 0x28)), lw, ink());
                }
                let mut inner = PathBuilder::new();
                inner.move_to(-r * 0.10 * eb.sx, r * 0.05);
                inner.line_to(sgn * r * 0.02, -r * 0.28);
                inner.line_to(r * 0.10 * eb.sx, r * 0.05);
                inner.close();
                if let Some(p) = inner.finish() {
                    ctx.fill_path(&p, rgb(0xD9, 0x99, 0x93));
                }
                ctx.restore();
            }
        }
        HeadCaseId::Turtle => {
            let mut pb = PathBuilder::new();
            pb.move_to(-rx * 1.18, head_cy - ry * 0.22);
            pb.quad_to(0.0, head_cy - ry * 1.44, rx * 1.18, head_cy - ry * 0.22);
            pb.quad_to(yaw.sin() * r * 0.22, head_cy - ry * 0.62, -rx * 1.18, head_cy - ry * 0.22);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb(0x4E, 0x62, 0x4D)), lw, ink());
            }
            let mut stitch = PathBuilder::new();
            stitch.move_to(-rx * 0.34, head_cy - ry * 0.90);
            stitch.line_to(0.0, head_cy - ry * 1.06);
            stitch.line_to(rx * 0.34, head_cy - ry * 0.90);
            if let Some(p) = stitch.finish() {
                ctx.stroke_path(&p, lw * 0.7, rgba(31, 27, 23, 0.34));
            }
        }
        HeadCaseId::Shaman => {
            let mut pb = PathBuilder::new();
            pb.move_to(-rx * 0.96, head_cy - ry * 0.22);
            pb.quad_to(-rx * 0.68, head_cy - ry * 1.12, 0.0, head_cy - ry * 1.04);
            pb.quad_to(rx * 0.68, head_cy - ry * 1.12, rx * 0.96, head_cy - ry * 0.22);
            pb.quad_to(rx * 0.46, head_cy - ry * 0.62, yaw.sin() * r * 0.18, head_cy - ry * 0.44);
            pb.quad_to(-rx * 0.46, head_cy - ry * 0.62, -rx * 0.96, head_cy - ry * 0.22);
            pb.close();
            if let Some(p) = pb.finish() {
                ctx.stroke_and_fill(&p, Some(rgb_arr(spec.hair_rgb)), lw, ink());
            }
            draw_shaman_antler(ctx, g, if yaw > 0.0 { -1.0 } else { 1.0 });
        }
        HeadCaseId::Vinyl => {
            ctx.stroke_arc(0.0, head_cy - ry * 0.08, rx * 1.16, rx * 1.16, 0.0, PI * 1.04, PI * 1.96, lw * 3.8, ink());
            ctx.stroke_arc(0.0, head_cy - ry * 0.08, rx * 1.16, rx * 1.16, 0.0, PI * 1.04, PI * 1.96, lw * 2.0, rgb(0xD4, 0x9A, 0x3E));
        }
        _ => {}
    }
}

/// Draws one swaying twig with twin leaves and blooming 5-petal wildflower for Botanist.
fn draw_botanist_twig(
    ctx: &mut DrawCtx,
    g: &BustGeom,
    lon: f32,
    len: f32,
    angle: f32,
    bloom_col: Color,
) {
    let (r, lw) = (g.r, g.lw);
    let b = g.proj(lon, -0.96, 0.98);
    ctx.save();
    ctx.translate(b.x, b.y);
    ctx.rotate(angle);
    ctx.stroke_quad(0.0, 0.0, r * 0.06, -len * 0.5, 0.0, -len, lw * 0.95, rgb(0x53, 0x3B, 0x27));
    ctx.stroke_and_fill_ellipse(
        r * 0.11, -len * 0.82, r * 0.14, r * 0.072, -0.4,
        Some(rgb(0x6F, 0xA2, 0x4F)), lw * 0.75, ink(),
    );
    ctx.stroke_and_fill_ellipse(
        -r * 0.10, -len * 0.62, r * 0.11, r * 0.058, 0.5,
        Some(rgb(0x82, 0xB8, 0x5D)), lw * 0.75, ink(),
    );
    if g.p_env > 0.05 {
        let br = r * 0.135 * g.p_env;
        for a in 0..5 {
            let ang = ((a as f32) / 5.0) * TAU + g.time * 1.5;
            ctx.stroke_and_fill_circle(
                ang.cos() * br, -len + ang.sin() * br, br * 0.55,
                Some(bloom_col), lw * 0.55, ink(),
            );
        }
        ctx.stroke_and_fill_circle(0.0, -len, br * 0.44, Some(rgb(0xF2, 0xC9, 0x4C)), lw * 0.55, ink());
    }
    ctx.restore();
}
