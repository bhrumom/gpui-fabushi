//! 2.5D editorial ink & Ben-Day halftone rendering for all 12 Buddhist Sutra figures
//! (`Shakya`, `Guanyin`, `Manjushri`, `Vimalakirti`, `Ksitigarbha`, `Ananda`,
//! `Kasyapa`, `Sudhana`, `Bodhidharma`, `Budai`, `Weituo`, `Longnv`).

use std::f32::consts::{PI, TAU};

use fabushi_ui_specs::avatar::{HeadCaseId, HeadCaseSpec};
use tiny_skia::{FillRule, Path, PathBuilder};

use super::canvas::{
    DrawCtx, HalftoneKind, ellipse_path, ink, ink_soft, push_arc, rgb, rgb_arr, rgba,
};
use super::face_base::BustGeom;

/// Layer A: reverse-parallax back props behind neck and head for Sutra figures.
pub(super) fn draw_sutra_back_prop(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    let (r, lw, rx, ry, head_cy) = (g.r, g.lw, g.rx, g.ry, g.head_cy);
    match spec.id {
        HeadCaseId::Shakya => {
            let (hr, hy) = (r * (1.28 + g.p_env * 0.14), head_cy - r * 0.05);
            ctx.fill_radial_glow(
                0.0, hy, hr * 1.15,
                &[(0.0, rgba(226, 182, 82, 0.16 + g.p_env * 0.24)), (1.0, rgba(226, 182, 82, 0.0))],
            );
            let ring = if g.p_env > 0.1 { rgb(207, 160, 58) } else { rgba(176, 134, 52, 0.68) };
            ctx.stroke_circle(0.0, hy, hr, lw * 1.05, ring);
            ctx.stroke_circle(0.0, hy, hr * 0.88, lw * 0.65, rgba(176, 134, 52, 0.34));
            if g.p_env > 0.08 {
                let spoke = rgba(207, 160, 58, g.p_env * 0.62);
                for i in 0..12 {
                    let (sa, ca) = ((i as f32 / 12.0) * TAU + g.time * 0.35).sin_cos();
                    ctx.stroke_line(ca * hr * 0.92, hy + sa * hr * 0.92, ca * hr * 1.16, hy + sa * hr * 1.16, lw * 0.8, spoke);
                }
            }
        }
        HeadCaseId::Guanyin => {
            ctx.stroke_circle(0.0, head_cy - r * 0.08, r * 1.24, lw * 0.85, rgba(92, 162, 148, 0.42));
            let mut pb = PathBuilder::new();
            pb.move_to(-rx * 0.92, head_cy - ry * 0.62);
            pb.cubic_to(-rx * 1.44, head_cy + ry * 0.10, -rx * 1.48, head_cy + ry * 1.20, -rx * 1.28, r * 1.44);
            pb.line_to(rx * 1.28, r * 1.44);
            pb.cubic_to(rx * 1.48, head_cy + ry * 1.20, rx * 1.44, head_cy + ry * 0.10, rx * 0.92, head_cy - ry * 0.62);
            pb.quad_to(0.0, head_cy - ry * 1.38, -rx * 0.92, head_cy - ry * 0.62);
            pb.close();
            if let Some(veil) = pb.finish() {
                ctx.fill_path(&veil, rgb(239, 234, 224));
                ctx.apply_halftone_clipped(&veil, FillRule::Winding, HalftoneKind::Light, 1.0);
                ctx.stroke_path(&veil, lw, ink());
            }
        }
        HeadCaseId::Manjushri => {
            ctx.save();
            ctx.translate(r * 0.72, r * 0.56);
            ctx.rotate(0.42);
            ctx.stroke_and_fill_round_rect(-r * 0.11, -r * 1.22, r * 0.22, r * 1.28, r * 0.06, Some(rgb(51, 83, 120)), lw * 0.9, ink());
            ctx.stroke_and_fill_round_rect(-r * 0.28, -r * 1.26, r * 0.56, r * 0.13, r * 0.04, Some(rgb(219, 175, 78)), lw * 0.9, ink());
            ctx.stroke_and_fill_round_rect(-r * 0.075, -r * 1.56, r * 0.15, r * 0.30, r * 0.04, Some(rgb(140, 51, 43)), lw * 0.85, ink());
            ctx.stroke_and_fill_circle(0.0, -r * 1.60, r * 0.09, Some(rgb(242, 206, 100)), lw * 0.8, ink());
            ctx.restore();
        }
        HeadCaseId::Vimalakirti => {
            let sw = (g.time * 2.0 + g.phase).sin() * r * 0.06;
            for sgn in [-1.0_f32, 1.0] {
                let mut pb = PathBuilder::new();
                pb.move_to(sgn * r * 0.58, head_cy - r * 0.25);
                pb.quad_to(sgn * r * 0.98 + sw, head_cy + r * 0.42, sgn * r * 0.88 + sw, r * 1.15);
                pb.line_to(sgn * r * 0.68 + sw, r * 1.12);
                pb.quad_to(sgn * r * 0.74 + sw, head_cy + r * 0.42, sgn * r * 0.44, head_cy - r * 0.18);
                pb.close();
                if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(rgb(74, 80, 86)), lw * 0.9, ink()); }
            }
        }
        HeadCaseId::Ksitigarbha => {
            let (sx, sy) = (-r * 0.94, head_cy - r * 0.28);
            ctx.stroke_line(sx, sy + r * 1.65, sx, sy - r * 0.55, lw * 2.5, ink());
            ctx.stroke_line(sx, sy + r * 1.65, sx, sy - r * 0.55, lw * 1.25, rgb(201, 155, 68));
            ctx.stroke_ellipse(sx, sy - r * 0.78, r * 0.22, r * 0.28, 0.0, lw * 1.35, rgb(201, 155, 68));
            ctx.stroke_ellipse(sx, sy - r * 0.78, r * 0.22, r * 0.28, 0.0, lw * 0.6, ink());
            let jingle = if g.p_env > 0.1 { (g.time * 26.0).sin() * r * 0.05 } else { (g.time * 2.0).sin() * r * 0.015 };
            for sgn in [-1.0_f32, 1.0] {
                ctx.stroke_and_fill_circle(sx + sgn * r * 0.20 + jingle, sy - r * 0.66, r * 0.065, Some(rgb(235, 208, 122)), lw * 0.7, ink());
            }
        }
        HeadCaseId::Ananda => {
            ctx.save();
            ctx.translate(r * 0.76, r * 0.52);
            ctx.rotate(0.46);
            ctx.stroke_and_fill_round_rect(-r * 0.16, -r * 1.15, r * 0.32, r * 1.26, r * 0.08, Some(rgb(229, 218, 195)), lw * 0.9, ink());
            ctx.fill_rect(-r * 0.17, -r * 0.64, r * 0.34, r * 0.11, rgb(184, 61, 50));
            ctx.stroke_rect(-r * 0.17, -r * 0.64, r * 0.34, r * 0.11, lw * 0.75, ink());
            ctx.stroke_and_fill_ellipse(0.0, -r * 1.15, r * 0.16, r * 0.06, 0.0, Some(rgb(154, 114, 69)), lw * 0.75, ink());
            ctx.restore();
        }
        HeadCaseId::Budai => {
            let puff = 1.0 + g.p_env * 0.18;
            ctx.save();
            ctx.translate(-r * 0.96, r * 0.38);
            ctx.scale(puff, puff);
            ctx.stroke_and_fill_ellipse(0.0, r * 0.24, r * 0.56, r * 0.68, -0.22, Some(rgb(201, 181, 140)), lw, ink());
            let mut knot = PathBuilder::new();
            knot.move_to(-r * 0.18, -r * 0.36);
            knot.line_to(-r * 0.32, -r * 0.60);
            knot.line_to(r * 0.14, -r * 0.56);
            knot.line_to(r * 0.04, -r * 0.34);
            knot.close();
            if let Some(kp) = knot.finish() { ctx.stroke_and_fill(&kp, Some(rgb(201, 181, 140)), lw * 0.9, ink()); }
            ctx.stroke_line(-r * 0.20, -r * 0.36, r * 0.08, -r * 0.33, lw * 1.6, rgb(125, 75, 40));
            ctx.restore();
        }
        HeadCaseId::Weituo => {
            let sw = (g.time * 2.8 + g.phase).sin() * r * 0.10;
            let mut pb = PathBuilder::new();
            pb.move_to(-r * 1.12, r * 1.05);
            pb.cubic_to(-r * 1.56, head_cy + r * 0.2 + sw, -r * 1.05, head_cy - r * 0.85, 0.0, head_cy - r * 0.72);
            pb.cubic_to(r * 1.05, head_cy - r * 0.85, r * 1.56, head_cy + r * 0.2 - sw, r * 1.12, r * 1.05);
            if let Some(p) = pb.finish() {
                ctx.stroke_path(&p, lw * 4.2, ink());
                ctx.stroke_path(&p, lw * 2.4, rgb(223, 184, 92));
            }
        }
        HeadCaseId::Longnv => {
            let sw = (g.time * 2.4 + g.phase).sin() * r * 0.08;
            let mut pb = PathBuilder::new();
            pb.move_to(-rx * 0.94, head_cy - ry * 0.36);
            pb.cubic_to(-rx * 1.44 + sw, head_cy + ry * 0.42, -rx * 1.38 - sw, head_cy + ry * 1.30, -rx * 1.18, head_cy + ry * 1.85);
            pb.line_to(rx * 1.18, head_cy + ry * 1.85);
            pb.cubic_to(rx * 1.38 + sw, head_cy + ry * 1.30, rx * 1.44 - sw, head_cy + ry * 0.42, rx * 0.94, head_cy - ry * 0.36);
            pb.close();
            if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(rgb_arr(spec.hair_rgb)), lw, ink()); }
        }
        _ => {}
    }
}

/// Layer B: Buddhist Sutra robes, diagonal kasaya, necklaces, clasps, patches & armor.
pub(super) fn draw_sutra_chest(
    ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom, chest_x: f32, torso_path: Option<&Path>,
) {
    let (r, lw, neck_y, sh_y) = (g.r, g.lw, g.neck_y, g.sh_y);
    match spec.id {
        HeadCaseId::Shakya | HeadCaseId::Ananda => {
            ctx.save();
            if let Some(tp) = torso_path { ctx.clip_path(tp, FillRule::Winding); }
            let mut pb = PathBuilder::new();
            pb.move_to(-r * 0.95, sh_y - r * 0.04);
            pb.quad_to(chest_x, sh_y + r * 0.44, r * 1.15, sh_y + r * 0.72);
            pb.line_to(r * 1.25, sh_y + r * 1.25);
            pb.line_to(-r * 1.25, sh_y + r * 1.25);
            pb.close();
            let fold = if spec.id == HeadCaseId::Shakya { rgb(179, 85, 42) } else { rgb(158, 104, 50) };
            if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(fold), lw * 0.9, ink()); }
            ctx.stroke_quad(-r * 0.95, sh_y - r * 0.04, chest_x, sh_y + r * 0.44, r * 1.15, sh_y + r * 0.72, lw * 1.3, rgb_arr(spec.suit_accent_rgb));
            ctx.restore();
        }
        HeadCaseId::Guanyin | HeadCaseId::Longnv => {
            ctx.stroke_quad(-r * 0.46, neck_y + r * 0.22, chest_x, sh_y + r * 0.50, r * 0.46, neck_y + r * 0.22, lw * 1.2, rgb_arr(spec.suit_accent_rgb));
            for i in -2_i32..=2 {
                let (px, py) = (chest_x + (i as f32) * r * 0.17, sh_y + r * 0.36 - (i.abs() as f32) * r * 0.06);
                let col = if i == 0 { rgb(223, 181, 82) } else { rgb(250, 246, 236) };
                ctx.stroke_and_fill_circle(px, py, r * if i == 0 { 0.075 } else { 0.045 }, Some(col), lw * 0.65, ink());
            }
        }
        HeadCaseId::Manjushri | HeadCaseId::Vimalakirti | HeadCaseId::Sudhana => {
            let mut pb = PathBuilder::new();
            pb.move_to(-r * 0.42, neck_y + r * 0.16);
            pb.line_to(chest_x + r * 0.24, sh_y + r * 0.84);
            pb.move_to(r * 0.42, neck_y + r * 0.16);
            pb.line_to(chest_x - r * 0.12, sh_y + r * 0.56);
            if let Some(p) = pb.finish() {
                ctx.stroke_path(&p, lw * 2.4, rgb_arr(spec.suit_accent_rgb));
                ctx.stroke_path(&p, lw * 0.85, ink());
            }
        }
        HeadCaseId::Ksitigarbha => {
            let (cx, cy) = (chest_x - r * 0.36, sh_y + r * 0.36);
            ctx.stroke_and_fill_circle(cx, cy, r * 0.14, Some(rgb(217, 167, 73)), lw * 0.9, ink());
            ctx.stroke_and_fill_circle(cx, cy, r * 0.065, Some(rgb(82, 156, 138)), lw * 0.7, ink());
        }
        HeadCaseId::Kasyapa => {
            ctx.save();
            if let Some(tp) = torso_path { ctx.clip_path(tp, FillRule::Winding); }
            ctx.fill_rect(chest_x - r * 0.68, sh_y + r * 0.20, r * 0.52, r * 0.42, rgb(107, 101, 93));
            ctx.stroke_rect(chest_x - r * 0.68, sh_y + r * 0.20, r * 0.52, r * 0.42, lw * 0.7, ink_soft());
            ctx.fill_rect(chest_x + r * 0.10, sh_y + r * 0.34, r * 0.58, r * 0.46, rgb(75, 81, 88));
            ctx.stroke_rect(chest_x + r * 0.10, sh_y + r * 0.34, r * 0.58, r * 0.46, lw * 0.7, ink_soft());
            ctx.restore();
        }
        HeadCaseId::Budai => {
            let mut pb = PathBuilder::new();
            pb.move_to(-r * 0.46, neck_y + r * 0.16);
            pb.quad_to(chest_x, sh_y + r * 0.66, r * 0.46, neck_y + r * 0.16);
            pb.close();
            if let Some(p) = pb.finish() { ctx.fill_path(&p, rgb_arr(spec.skin_rgb)); }
            for i in -3..=3 {
                let t = (i as f32) / 3.0;
                ctx.stroke_and_fill_circle(
                    chest_x + t * r * 0.54, sh_y + r * 0.16 + (1.0 - t * t) * r * 0.32,
                    r * 0.105, Some(rgb(125, 75, 40)), lw * 0.85, ink(),
                );
            }
        }
        HeadCaseId::Weituo => {
            let mut pb = PathBuilder::new();
            pb.move_to(chest_x, sh_y + r * 0.14);
            pb.line_to(chest_x + r * 0.32, sh_y + r * 0.36);
            pb.line_to(chest_x, sh_y + r * 0.62);
            pb.line_to(chest_x - r * 0.32, sh_y + r * 0.36);
            pb.close();
            if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(rgb(220, 178, 82)), lw * 0.9, ink()); }
            ctx.stroke_and_fill_circle(chest_x, sh_y + r * 0.38, r * 0.10, Some(rgb(168, 50, 42)), lw * 0.75, ink());
        }
        _ => {}
    }
}

/// Layer C (pre-head): outer crimson meditation hood for Bodhidharma.
pub(super) fn draw_sutra_back_head_ornament(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    if spec.id != HeadCaseId::Bodhidharma { return; }
    let (r, lw, rx, ry, head_cy) = (g.r, g.lw, g.rx, g.ry, g.head_cy);
    if let Some(hood) = ellipse_path(0.0, head_cy + ry * 0.02, rx * 1.24, ry * 1.20, 0.0) {
        ctx.fill_path(&hood, rgb(168, 50, 42));
        ctx.apply_halftone_clipped(&hood, FillRule::Winding, HalftoneKind::Medium, 0.42);
        ctx.stroke_path(&hood, lw, ink());
    }
    ctx.stroke_and_fill_ellipse(g.yaw.sin() * r * 0.14, head_cy + ry * 0.06, rx * 0.96, ry * 0.95, 0.0, Some(rgb(79, 22, 18)), lw * 0.9, ink());
}

/// Layer C (inside head clip): shaved-monk crown dots, rosy cheeks, and elder brow creases.
pub(super) fn draw_sutra_head_surface(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    let (r, lw, rx, ry, head_cy) = (g.r, g.lw, g.rx, g.ry, g.head_cy);
    if matches!(spec.id, HeadCaseId::Ksitigarbha | HeadCaseId::Ananda | HeadCaseId::Kasyapa) {
        let bp = g.proj(0.0, -0.68, 1.0);
        if bp.z > 0.15 {
            for dx in [-0.14_f32, 0.0, 0.14] {
                ctx.fill_circle(bp.x + dx * r * bp.sx, bp.y, r * 0.026, rgba(72, 54, 42, 0.34));
            }
        }
        ctx.fill_ellipse(-rx * 0.28, head_cy - ry * 0.56, rx * 0.28, ry * 0.14, -0.35, rgba(255, 252, 244, 0.24));
    }
    if matches!(spec.id, HeadCaseId::Budai | HeadCaseId::Sudhana | HeadCaseId::Longnv) {
        let blush = if spec.id == HeadCaseId::Longnv { rgba(196, 68, 56, 0.34) } else { rgba(208, 104, 84, 0.26) };
        for sgn in [-1.0_f32, 1.0] {
            let ch = g.proj(sgn * 0.48, 0.22, 1.0);
            if ch.z > 0.12 { ctx.fill_ellipse(ch.x, ch.y, r * 0.13 * ch.sx, r * 0.08, 0.0, blush); }
        }
    }
    if spec.id == HeadCaseId::Kasyapa {
        let f = g.proj(0.0, -0.36, 1.0);
        if f.z > 0.2 {
            let c = rgba(31, 27, 23, 0.34);
            ctx.stroke_quad(f.x - r * 0.24 * f.sx, f.y, f.x, f.y - r * 0.04, f.x + r * 0.24 * f.sx, f.y, lw * 0.7, c);
            ctx.stroke_quad(f.x - r * 0.18 * f.sx, f.y - r * 0.08, f.x, f.y - r * 0.11, f.x + r * 0.18 * f.sx, f.y - r * 0.08, lw * 0.7, c);
        }
    }
}

/// Layer E (after mouth): Sutra forehead urna (白毫) and iconic beards/mustaches.
pub(super) fn draw_sutra_facial_hair(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    let (r, lw, rx) = (g.r, g.lw, g.rx);
    if matches!(spec.id, HeadCaseId::Shakya | HeadCaseId::Guanyin | HeadCaseId::Manjushri | HeadCaseId::Ksitigarbha) {
        let ur = g.proj(0.0, -0.26, 1.02);
        if ur.z > 0.2 {
            let col = if matches!(spec.id, HeadCaseId::Shakya | HeadCaseId::Guanyin) { rgb(200, 66, 54) } else { rgb(219, 175, 78) };
            ctx.stroke_and_fill_circle(ur.x, ur.y, r * 0.042, Some(col), lw * 0.55, ink());
        }
    }
    match spec.id {
        HeadCaseId::Vimalakirti => {
            let mst = g.proj(0.0, 0.35, 1.03);
            if mst.z > 0.1 {
                ctx.stroke_quad(mst.x - r * 0.25 * mst.sx, mst.y + r * 0.08, mst.x, mst.y - r * 0.06, mst.x + r * 0.25 * mst.sx, mst.y + r * 0.08, lw * 1.15, rgb_arr(spec.hair_rgb));
            }
            let gt = g.proj(0.0, 0.68, 1.03);
            if gt.z > 0.1 {
                let mut pb = PathBuilder::new();
                pb.move_to(gt.x - r * 0.11 * gt.sx, gt.y - r * 0.02);
                pb.quad_to(gt.x, gt.y + r * 0.34, gt.x + r * 0.11 * gt.sx, gt.y - r * 0.02);
                pb.close();
                if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(rgb_arr(spec.hair_rgb)), lw * 0.75, ink()); }
            }
        }
        HeadCaseId::Bodhidharma => {
            let bd = g.proj(0.0, 0.56, 1.03);
            if bd.z > -0.1 {
                let mut pb = PathBuilder::new();
                pb.move_to(bd.x - rx * 0.84 * bd.sx, bd.y - r * 0.34);
                pb.cubic_to(bd.x - rx * 0.94 * bd.sx, bd.y + r * 0.42, bd.x - r * 0.34, bd.y + r * 0.64, bd.x, bd.y + r * 0.62);
                pb.cubic_to(bd.x + r * 0.34, bd.y + r * 0.64, bd.x + rx * 0.94 * bd.sx, bd.y + r * 0.42, bd.x + rx * 0.84 * bd.sx, bd.y - r * 0.34);
                pb.quad_to(bd.x + r * 0.38 * bd.sx, bd.y + r * 0.06, bd.x, bd.y - r * 0.02);
                pb.quad_to(bd.x - r * 0.38 * bd.sx, bd.y + r * 0.06, bd.x - rx * 0.84 * bd.sx, bd.y - r * 0.34);
                pb.close();
                if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(rgb(37, 32, 30)), lw * 0.95, ink()); }
                let mp = g.proj(0.0, 0.45, 1.01);
                if mp.z > 0.05 {
                    ctx.stroke_line(mp.x - r * 0.12 * mp.sx, mp.y, mp.x + r * 0.12 * mp.sx, mp.y, lw * 0.85, rgb(201, 159, 124));
                }
            }
        }
        HeadCaseId::Kasyapa => {
            let bd = g.proj(0.0, 0.62, 1.04);
            if bd.z > 0.05 {
                let sway = (g.time * 1.8 + g.phase).sin() * r * 0.045;
                let mut pb = PathBuilder::new();
                pb.move_to(bd.x - r * 0.30 * bd.sx, bd.y - r * 0.10);
                pb.quad_to(bd.x - r * 0.24 * bd.sx, bd.y + r * 0.42, bd.x + sway, bd.y + r * 0.66);
                pb.quad_to(bd.x + r * 0.24 * bd.sx, bd.y + r * 0.42, bd.x + r * 0.30 * bd.sx, bd.y - r * 0.10);
                pb.close();
                if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(rgb(236, 231, 220)), lw * 0.9, ink()); }
                let s = rgba(31, 27, 23, 0.34);
                ctx.stroke_line(bd.x - r * 0.08 * bd.sx, bd.y + r * 0.05, bd.x - r * 0.04 + sway * 0.6, bd.y + r * 0.46, lw * 0.62, s);
                ctx.stroke_line(bd.x + r * 0.08 * bd.sx, bd.y + r * 0.05, bd.x + r * 0.05 + sway * 0.6, bd.y + r * 0.44, lw * 0.62, s);
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_skull_hair_cap(
    ctx: &mut DrawCtx, g: &BustGeom, hair_col: tiny_skia::Color,
    arc_y_off: f32, arc_rx_scale: f32, mid_q_x: f32, mid_q_y: f32, center_x: f32, center_y: f32, left_end_y: f32,
) {
    let (rx, ry, head_cy) = (g.rx, g.ry, g.head_cy);
    let mut pb = PathBuilder::new();
    push_arc(&mut pb, 0.0, head_cy - ry * arc_y_off, rx * arc_rx_scale, rx * arc_rx_scale, 0.0, PI * 1.04, PI * 1.96, true);
    pb.quad_to(rx * mid_q_x, head_cy - ry * mid_q_y, center_x, head_cy - ry * center_y);
    pb.quad_to(-rx * mid_q_x, head_cy - ry * mid_q_y, -rx * 0.99, head_cy - ry * left_end_y);
    pb.close();
    if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(hair_col), g.lw, ink()); }
}

/// Layer F: front hair, spiral curls & ushnisha, lotus crown, five knots, scholar cap,
/// twin buns + ribbons, crimson hood, winged helmet, and coral dragon-pins.
pub(super) fn draw_sutra_front_headwear(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    let (r, lw, rx, ry, head_cy) = (g.r, g.lw, g.rx, g.ry, g.head_cy);
    let hair = rgb_arr(spec.hair_rgb);
    let (sx10, sx12) = (g.yaw.sin() * r * 0.10, g.yaw.sin() * r * 0.12);

    match spec.id {
        HeadCaseId::Shakya => {
            ctx.stroke_and_fill_ellipse(sx10 * 0.6, head_cy - ry * 1.04, rx * 0.44, ry * 0.32, 0.0, Some(hair), lw, ink());
            draw_skull_hair_cap(ctx, g, hair, 0.16, 1.02, 0.55, 0.52, sx10, 0.48, 0.22);
            let curl = rgba(218, 224, 240, 0.34);
            for (cx0, cy0) in [(-0.52_f32, -0.66_f32), (-0.18, -0.74), (0.18, -0.74), (0.52, -0.66), (-0.30, -0.92), (0.30, -0.92), (0.0, -1.08)] {
                ctx.stroke_arc(cx0 * rx + sx10 * 0.7, head_cy + cy0 * ry, r * 0.08, r * 0.08, 0.0, 0.3, PI * 1.75, lw * 0.72, curl);
            }
        }
        HeadCaseId::Guanyin => {
            ctx.stroke_and_fill_ellipse(sx12 * 0.6, head_cy - ry * 1.08, rx * 0.48, ry * 0.34, 0.0, Some(hair), lw, ink());
            draw_skull_hair_cap(ctx, g, hair, 0.06, 1.02, 0.48, 0.56, sx12 * 0.5, 0.48, 0.18);
            let cr = g.proj(0.0, -0.78, 1.04);
            let mut pb = PathBuilder::new();
            pb.move_to(cr.x - r * 0.46 * cr.sx, cr.y + r * 0.14);
            pb.line_to(cr.x - r * 0.30 * cr.sx, cr.y - r * 0.18);
            pb.line_to(cr.x - r * 0.14 * cr.sx, cr.y + r * 0.02);
            pb.line_to(cr.x, cr.y - r * 0.36);
            pb.line_to(cr.x + r * 0.14 * cr.sx, cr.y + r * 0.02);
            pb.line_to(cr.x + r * 0.30 * cr.sx, cr.y - r * 0.18);
            pb.line_to(cr.x + r * 0.46 * cr.sx, cr.y + r * 0.14);
            pb.close();
            if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(rgb(219, 177, 82)), lw * 0.9, ink()); }
            ctx.stroke_and_fill_circle(cr.x, cr.y - r * 0.12, r * 0.065, Some(rgb(200, 66, 54)), lw * 0.6, ink());
        }
        HeadCaseId::Manjushri => {
            draw_skull_hair_cap(ctx, g, hair, 0.06, 1.02, 0.48, 0.54, sx12 * 0.5, 0.48, 0.18);
            for (kx, ky, kr) in [(-0.62_f32, -0.82_f32, 0.19_f32), (-0.32, -1.04, 0.20), (0.0, -1.14, 0.22), (0.32, -1.04, 0.20), (0.62, -0.82, 0.19)] {
                let (cx, cy) = (kx * rx + sx12 * 0.7, head_cy + ky * ry);
                ctx.stroke_and_fill_circle(cx, cy, r * kr, Some(hair), lw * 0.9, ink());
                ctx.stroke_line(cx - r * 0.12, cy + r * kr * 0.72, cx + r * 0.12, cy + r * kr * 0.72, lw * 1.1, rgb(219, 175, 78));
            }
        }
        HeadCaseId::Vimalakirti => {
            let mut pb = PathBuilder::new();
            pb.move_to(-rx * 0.98, head_cy - ry * 0.36);
            pb.cubic_to(-rx * 1.04, head_cy - ry * 1.18, -rx * 0.44, head_cy - ry * 1.38, sx10, head_cy - ry * 1.24);
            pb.cubic_to(rx * 0.44, head_cy - ry * 1.38, rx * 1.04, head_cy - ry * 1.18, rx * 0.98, head_cy - ry * 0.36);
            pb.quad_to(0.0, head_cy - ry * 0.56, -rx * 0.98, head_cy - ry * 0.36);
            pb.close();
            if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(rgb(74, 80, 86)), lw, ink()); }
            let jp = g.proj(0.0, -0.78, 1.03);
            if jp.z > 0.1 {
                ctx.stroke_and_fill_round_rect(jp.x - r * 0.11 * jp.sx, jp.y - r * 0.14, r * 0.22 * jp.sx, r * 0.24, r * 0.04, Some(rgb(124, 181, 162)), lw * 0.75, ink());
            }
        }
        HeadCaseId::Sudhana => {
            let sw = (g.time * 3.0 + g.phase).sin() * r * 0.06;
            draw_skull_hair_cap(ctx, g, hair, 0.04, 1.03, 0.44, 0.52, sx12 * 0.5, 0.42, 0.16);
            for sgn in [-1.0_f32, 1.0] {
                let bp = g.proj(sgn * 0.66, -0.80, 1.02);
                ctx.stroke_quad(bp.x + sgn * r * 0.14, bp.y + r * 0.02, bp.x + sgn * r * 0.38 + sw, bp.y + r * 0.28, bp.x + sgn * r * 0.32 + sw, bp.y + r * 0.62, lw * 2.0, rgb(201, 75, 62));
                ctx.stroke_and_fill_circle(bp.x, bp.y - r * 0.10, r * 0.25, Some(hair), lw, ink());
                ctx.stroke_arc(bp.x, bp.y - r * 0.02, r * 0.22, r * 0.22, 0.0, 0.3, PI - 0.3, lw * 1.7, rgb(201, 75, 62));
            }
        }
        HeadCaseId::Bodhidharma => {
            let mut pb = PathBuilder::new();
            pb.move_to(-rx * 1.20, head_cy - ry * 0.20);
            pb.cubic_to(-rx * 1.18, head_cy - ry * 1.40, rx * 1.18, head_cy - ry * 1.40, rx * 1.20, head_cy - ry * 0.20);
            pb.quad_to(g.yaw.sin() * r * 0.20, head_cy - ry * 0.68, -rx * 1.20, head_cy - ry * 0.20);
            pb.close();
            if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(rgb(168, 50, 42)), lw, ink()); }
        }
        HeadCaseId::Weituo => {
            let mut helm = PathBuilder::new();
            helm.move_to(-rx * 1.02, head_cy - ry * 0.24);
            helm.cubic_to(-rx * 1.04, head_cy - ry * 1.24, rx * 1.04, head_cy - ry * 1.24, rx * 1.02, head_cy - ry * 0.24);
            helm.quad_to(0.0, head_cy - ry * 0.56, -rx * 1.02, head_cy - ry * 0.24);
            helm.close();
            if let Some(p) = helm.finish() { ctx.stroke_and_fill(&p, Some(rgb(220, 178, 82)), lw, ink()); }
            let mut plume = PathBuilder::new();
            plume.move_to(sx10 - r * 0.10, head_cy - ry * 1.06);
            plume.quad_to(sx10, head_cy - ry * 1.54, sx10 + r * 0.16, head_cy - ry * 1.38);
            plume.quad_to(sx10 + r * 0.12, head_cy - ry * 1.06, sx10 - r * 0.10, head_cy - ry * 1.06);
            plume.close();
            if let Some(p) = plume.finish() { ctx.stroke_and_fill(&p, Some(rgb(184, 58, 48)), lw * 0.85, ink()); }
            for sgn in [-1.0_f32, 1.0] {
                let wb = g.proj(sgn * 0.86, -0.52, 1.04);
                let mut wing = PathBuilder::new();
                wing.move_to(wb.x, wb.y + r * 0.12);
                wing.quad_to(wb.x + sgn * r * 0.34, wb.y - r * 0.22, wb.x + sgn * r * 0.44, wb.y - r * 0.56);
                wing.quad_to(wb.x + sgn * r * 0.18, wb.y - r * 0.28, wb.x - sgn * r * 0.04, wb.y - r * 0.08);
                wing.close();
                if let Some(p) = wing.finish() { ctx.stroke_and_fill(&p, Some(rgb(235, 208, 122)), lw * 0.85, ink()); }
            }
        }
        HeadCaseId::Longnv => {
            draw_skull_hair_cap(ctx, g, hair, 0.06, 1.02, 0.46, 0.58, sx12 * 0.5, 0.42, 0.18);
            for sgn in [-1.0_f32, 1.0] {
                let hp = g.proj(sgn * 0.52, -0.82, 1.04);
                let mut pb = PathBuilder::new();
                pb.move_to(hp.x, hp.y + r * 0.06);
                pb.quad_to(hp.x + sgn * r * 0.18, hp.y - r * 0.24, hp.x + sgn * r * 0.30, hp.y - r * 0.46);
                pb.move_to(hp.x + sgn * r * 0.16, hp.y - r * 0.20);
                pb.line_to(hp.x + sgn * r * 0.32, hp.y - r * 0.18);
                if let Some(p) = pb.finish() {
                    ctx.stroke_path(&p, lw * 2.6, ink());
                    ctx.stroke_path(&p, lw * 1.3, rgb(228, 132, 116));
                }
                ctx.stroke_and_fill_circle(hp.x, hp.y + r * 0.04, r * 0.075, Some(rgb(250, 246, 238)), lw * 0.7, ink());
            }
        }
        _ => {}
    }
}
