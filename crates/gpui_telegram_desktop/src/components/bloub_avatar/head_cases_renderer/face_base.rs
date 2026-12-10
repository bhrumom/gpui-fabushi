//! Shared 2.5D editorial bust base layers for all 30 Head Cases characters:
//! head & torso silhouettes, strictly clipped Ben-Day halftone shading, neck, ears,
//! expressive editorial eyes & brows, 3/4 profile protruding nose, and mouth.

use std::f32::consts::{PI, TAU};

use fabushi_ui_specs::avatar::{
    HeadCaseBrowKind, HeadCaseFramePose, HeadCaseId, HeadCaseNoseKind, HeadCaseSpec,
    project_head_point,
};
use tiny_skia::{FillRule, Path, PathBuilder, Rect};

use super::canvas::{
    DrawCtx, HalftoneKind, ellipse_path, ink, ink_soft, push_arc, rgb, rgb_arr, rgba, smoothstep,
};

/// 2.5D projected head-surface point in bust-local `f32` pixels.
#[derive(Debug, Clone, Copy)]
pub struct Proj2D { pub x: f32, pub y: f32, pub z: f32, pub sx: f32 }

/// Shared per-frame bust geometry & animation parameters passed across all render layers.
#[derive(Debug, Clone, Copy)]
pub struct BustGeom {
    pub r: f32, pub lw: f32, pub rx: f32, pub ry: f32,
    pub head_cy: f32, pub neck_y: f32, pub sh_y: f32,
    pub yaw: f32, pub pitch: f32, pub roll: f32,
    pub time: f32, pub phase: f32, pub p_t: f32, pub p_env: f32,
    pub eyes_closed: bool, pub happy_squint: bool, pub kitsune_mask_lift: f32,
}

impl BustGeom {
    pub fn from_pose(pose: &HeadCaseFramePose, spec: &HeadCaseSpec, r: f32) -> Self {
        let lw = (r * 0.036).clamp(0.95, 1.72);
        let (rx, ry, head_cy) = (r * (spec.head_w as f32), r * (spec.head_h as f32), -r * 0.28);
        let neck_y = head_cy + ry * 0.90;
        let p_env = pose.power_env as f32;
        Self {
            r, lw, rx, ry, head_cy, neck_y, sh_y: neck_y + r * 0.32,
            yaw: pose.yaw as f32, pitch: pose.pitch as f32, roll: pose.roll as f32,
            time: pose.time_sec as f32, phase: pose.phase as f32,
            p_t: pose.power_t as f32, p_env,
            eyes_closed: pose.eyes_closed(), happy_squint: pose.happy_squint,
            kitsune_mask_lift: if spec.id == HeadCaseId::Kitsune { p_env } else { 0.0 },
        }
    }

    #[inline]
    pub fn proj(&self, lon: f32, lat: f32, r_scale: f32) -> Proj2D {
        let pt = project_head_point(
            f64::from(lon), f64::from(lat), f64::from(r_scale),
            f64::from(self.yaw), f64::from(self.pitch),
            f64::from(self.rx), f64::from(self.ry), f64::from(self.head_cy),
        );
        Proj2D { x: pt.x as f32, y: pt.y as f32, z: pt.z as f32, sx: pt.sx as f32 }
    }
}

/// Traces the editorial head silhouette contour for any of the 30 Head Cases characters.
pub fn trace_head_path(id: HeadCaseId, rx: f32, ry: f32, yaw: f32, head_cy: f32) -> Option<Path> {
    match id {
        HeadCaseId::Astro | HeadCaseId::Diver => {
            ellipse_path(0.0, head_cy - ry * 0.02, rx * 1.06, ry * 1.02, 0.0)
        }
        HeadCaseId::Tiger | HeadCaseId::Mecha | HeadCaseId::Bodhidharma => {
            let k = 0.74_f32;
            let mut pb = PathBuilder::new();
            pb.move_to(0.0, head_cy - ry);
            pb.cubic_to(rx * 0.90, head_cy - ry, rx * 1.03, head_cy - ry * 0.42, rx * 1.00, head_cy + ry * 0.14);
            pb.cubic_to(rx * 0.96, head_cy + ry * 0.72, rx * k, head_cy + ry * 1.01, 0.0, head_cy + ry * 1.01);
            pb.cubic_to(-rx * k, head_cy + ry * 1.01, -rx * 0.96, head_cy + ry * 0.72, -rx * 1.00, head_cy + ry * 0.14);
            pb.cubic_to(-rx * 1.03, head_cy - ry * 0.42, -rx * 0.90, head_cy - ry, 0.0, head_cy - ry);
            pb.close();
            pb.finish()
        }
        HeadCaseId::Catbot | HeadCaseId::Budai | HeadCaseId::Sudhana => {
            let mut pb = PathBuilder::new();
            pb.move_to(0.0, head_cy - ry * 0.96);
            pb.cubic_to(rx * 0.88, head_cy - ry * 0.96, rx * 1.07, head_cy - ry * 0.18, rx * 1.04, head_cy + ry * 0.25);
            pb.cubic_to(rx * 0.98, head_cy + ry * 0.86, rx * 0.54, head_cy + ry * 1.02, 0.0, head_cy + ry * 1.02);
            pb.cubic_to(-rx * 0.54, head_cy + ry * 1.02, -rx * 0.98, head_cy + ry * 0.86, -rx * 1.04, head_cy + ry * 0.25);
            pb.cubic_to(-rx * 1.07, head_cy - ry * 0.18, -rx * 0.88, head_cy - ry * 0.96, 0.0, head_cy - ry * 0.96);
            pb.close();
            pb.finish()
        }
        _ => {
            let jaw_shift = yaw.sin() * rx * 0.05;
            let mut pb = PathBuilder::new();
            pb.move_to(0.0, head_cy - ry);
            pb.cubic_to(rx * 0.74, head_cy - ry, rx * 1.02, head_cy - ry * 0.44, rx * 0.98, head_cy + ry * 0.12);
            pb.cubic_to(rx * 0.92, head_cy + ry * 0.68, rx * 0.50 + jaw_shift, head_cy + ry * 1.01, jaw_shift * 0.4, head_cy + ry * 1.02);
            pb.cubic_to(-rx * 0.50 + jaw_shift, head_cy + ry * 1.01, -rx * 0.92, head_cy + ry * 0.68, -rx * 0.98, head_cy + ry * 0.12);
            pb.cubic_to(-rx * 1.02, head_cy - ry * 0.44, -rx * 0.74, head_cy - ry, 0.0, head_cy - ry);
            pb.close();
            pb.finish()
        }
    }
}

/// Traces the shared shoulder/bust torso contour.
pub fn trace_torso_path(r: f32, neck_y: f32, sh_y: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(-r * 0.34, neck_y + r * 0.16);
    pb.cubic_to(-r * 0.82, sh_y + r * 0.04, -r * 1.24, sh_y + r * 0.30, -r * 1.32, sh_y + r * 1.12);
    pb.line_to(r * 1.32, sh_y + r * 1.12);
    pb.cubic_to(r * 1.24, sh_y + r * 0.30, r * 0.82, sh_y + r * 0.04, r * 0.34, neck_y + r * 0.16);
    pb.close();
    pb.finish()
}

/// Draws base torso fill, strictly clipped Ben-Day halftone shadow crescent, and ink contour.
pub fn draw_torso_base(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) -> Option<Path> {
    let torso = trace_torso_path(g.r, g.neck_y, g.sh_y)?;
    let dark = matches!(spec.id, HeadCaseId::Phantom | HeadCaseId::Catbot);
    ctx.fill_path(&torso, rgb_arr(spec.suit_rgb));
    ctx.save();
    ctx.clip_path(&torso, FillRule::Winding);
    ctx.fill_halftone_clipped(if dark { HalftoneKind::White } else { HalftoneKind::Light }, 1.0);
    if let Some(shadow) = ellipse_path(
        g.r * 0.68 - g.yaw * g.r * 0.16, g.sh_y + g.r * 0.56, g.r * 0.92, g.r * 0.98, 0.2,
    ) {
        ctx.clip_path(&shadow, FillRule::Winding);
        ctx.fill_halftone_clipped(if dark { HalftoneKind::White } else { HalftoneKind::Medium }, 0.66);
    }
    ctx.restore();
    ctx.stroke_path(&torso, g.lw, ink());
    Some(torso)
}

/// Draws the neck cylinder with strictly clipped Ben-Day chin cast shadow.
pub fn draw_neck(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    if matches!(spec.id, HeadCaseId::Astro | HeadCaseId::Diver) { return; }
    let (r, lw, ry, head_cy, neck_y) = (g.r, g.lw, g.ry, g.head_cy, g.neck_y);
    let mut pb = PathBuilder::new();
    pb.move_to(-r * 0.25, head_cy + ry * 0.72);
    pb.line_to(-r * 0.28, neck_y + r * 0.34);
    pb.quad_to(0.0, neck_y + r * 0.48, r * 0.28, neck_y + r * 0.34);
    pb.line_to(r * 0.25, head_cy + ry * 0.72);
    pb.close();
    let Some(neck) = pb.finish() else { return; };
    let neck_col = match spec.id {
        HeadCaseId::Phantom => rgb(37, 39, 44),
        HeadCaseId::Glitch => rgb(166, 58, 50),
        _ => rgb_arr(spec.skin_rgb),
    };
    ctx.fill_path(&neck, neck_col);
    ctx.save();
    ctx.clip_path(&neck, FillRule::Winding);
    if let Some(chin_sh) = ellipse_path(0.0, head_cy + ry * 0.96, r * 0.36, r * 0.26, 0.0) {
        ctx.clip_path(&chin_sh, FillRule::Winding);
        let ht = if matches!(spec.id, HeadCaseId::Phantom | HeadCaseId::Catbot) {
            HalftoneKind::White
        } else {
            HalftoneKind::Heavy
        };
        ctx.fill_halftone_clipped(ht, 0.56);
    }
    ctx.restore();
    ctx.stroke_path(&neck, lw, ink());
}

/// Draws left (`-1.0`) or right (`1.0`) depth-sorted ear, earlobe, earring, dial, or headphone cup.
pub fn draw_ear(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom, side: f32) {
    if matches!(
        spec.id,
        HeadCaseId::Astro | HeadCaseId::Diver | HeadCaseId::Catbot
            | HeadCaseId::Turtle | HeadCaseId::Glitch | HeadCaseId::Phantom
    ) {
        return;
    }
    let e = g.proj(side * 1.44, 0.07, 1.02);
    if e.z < -0.58 { return; }
    let (r, lw) = (g.r, g.lw);
    let long_lobe = matches!(
        spec.id,
        HeadCaseId::Shakya | HeadCaseId::Guanyin | HeadCaseId::Budai | HeadCaseId::Ksitigarbha
    );
    let foreshorten = (0.55 + (1.0 - e.z.abs()) * 0.52).clamp(0.45, 1.05);
    let ear_rx = r * if spec.id == HeadCaseId::Mecha { 0.16 } else { 0.135 } * foreshorten;
    let ear_ry = r * if long_lobe { 0.34 } else if spec.id == HeadCaseId::Mecha { 0.23 } else { 0.20 };
    let ear_off_y = if long_lobe { r * 0.11 } else { 0.0 };

    match spec.id {
        HeadCaseId::Mecha => {
            ctx.stroke_and_fill_round_rect(
                e.x - ear_rx, e.y - ear_ry, ear_rx * 2.0, ear_ry * 2.0, ear_rx * 0.45,
                Some(rgb(197, 154, 75)), lw, ink(),
            );
            ctx.stroke_line(e.x, e.y - ear_ry, e.x + side * r * 0.06, e.y - ear_ry - r * 0.34, lw, ink());
            let tip = if g.p_env > 0.1 { rgb(110, 230, 245) } else { rgb(217, 90, 58) };
            ctx.stroke_and_fill_circle(e.x + side * r * 0.06, e.y - ear_ry - r * 0.36, r * 0.065, Some(tip), lw * 0.8, ink());
        }
        HeadCaseId::Vinyl => {
            let cs = (0.65 + (1.0 - e.z.abs()) * 0.45).clamp(0.55, 1.1);
            ctx.stroke_and_fill_ellipse(e.x, e.y, r * 0.23 * cs, r * 0.35, 0.0, Some(rgb(43, 44, 50)), lw * 1.05, ink());
            ctx.stroke_and_fill_ellipse(e.x, e.y, r * 0.13 * cs, r * 0.21, 0.0, Some(rgb(212, 154, 62)), lw * 0.8, ink());
        }
        _ => {
            ctx.stroke_and_fill_ellipse(e.x, e.y + ear_off_y, ear_rx, ear_ry, side * 0.08, Some(rgb_arr(spec.skin_rgb)), lw, ink());
            let (a0, a1) = if side > 0.0 { (-0.9, 1.1) } else { (2.2, 4.2) };
            ctx.stroke_arc(e.x - side * ear_rx * 0.12, e.y + ear_off_y * 0.5, ear_rx * 0.42, ear_rx * 0.42, 0.0, a0, a1, lw * 0.72, ink_soft());
            if spec.id == HeadCaseId::Bodhidharma {
                let hy = e.y + ear_ry * 0.96;
                ctx.stroke_circle(e.x, hy, r * 0.13, lw * 1.45, rgb(223, 177, 72));
                ctx.stroke_circle(e.x, hy, r * 0.13, lw * 0.55, ink());
            } else if matches!(spec.id, HeadCaseId::Guanyin | HeadCaseId::Longnv) {
                let drop_col = if spec.id == HeadCaseId::Guanyin { rgb(106, 184, 166) } else { rgb(244, 236, 226) };
                ctx.stroke_and_fill_circle(e.x, e.y + ear_off_y + ear_ry * 0.85, r * 0.058, Some(drop_col), lw * 0.65, ink());
            }
        }
    }
}

/// Draws head base fill, strictly clipped Ben-Day halftone crescent shadows, clipped surface
/// textures, and crisp outer head ink contour.
pub fn draw_head_base_with_halftone(
    ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom, draw_surface_details: impl FnOnce(&mut DrawCtx),
) {
    let Some(head_path) = trace_head_path(spec.id, g.rx, g.ry, g.yaw, g.head_cy) else { return; };
    let head_col = match spec.id {
        HeadCaseId::Astro => rgb(229, 224, 213),
        HeadCaseId::Diver => rgb(188, 132, 79),
        HeadCaseId::Phantom => rgb(38, 40, 46),
        HeadCaseId::Kitsune if g.kitsune_mask_lift <= 0.25 => rgb(242, 236, 226),
        _ => rgb_arr(spec.skin_rgb),
    };
    ctx.fill_path(&head_path, head_col);

    ctx.save();
    ctx.clip_path(&head_path, FillRule::Winding);
    ctx.fill_halftone_clipped(HalftoneKind::Light, 1.0);

    // Dynamic 2.5D Ben-Day halftone shadow crescent (EvenOdd rect minus offset light oval)
    ctx.save();
    let mut crescent_pb = PathBuilder::new();
    if let Some(bound) = Rect::from_xywh(-g.rx * 1.4, g.head_cy - g.ry * 1.4, g.rx * 2.8, g.ry * 2.8) {
        crescent_pb.push_rect(bound);
    }
    push_arc(
        &mut crescent_pb, -g.rx * 0.24 - g.yaw.sin() * g.rx * 0.14, g.head_cy - g.ry * 0.24,
        g.rx * 0.88, g.ry * 0.88, -0.18, 0.0, TAU, true,
    );
    crescent_pb.close();
    let dark_head = matches!(spec.id, HeadCaseId::Phantom | HeadCaseId::Catbot);
    if let Some(crescent) = crescent_pb.finish() {
        ctx.clip_path(&crescent, FillRule::EvenOdd);
        ctx.fill_halftone_clipped(if dark_head { HalftoneKind::White } else { HalftoneKind::Medium }, 1.0);
        if let Some(deep) = ellipse_path(
            g.rx * (0.60 - g.yaw.sin() * 0.16), g.head_cy + g.ry * 0.58, g.rx * 0.82, g.ry * 0.72, 0.0,
        ) {
            ctx.clip_path(&deep, FillRule::Winding);
            ctx.fill_halftone_clipped(if dark_head { HalftoneKind::White } else { HalftoneKind::Heavy }, 0.40);
        }
    }
    ctx.restore();

    draw_surface_details(ctx);
    ctx.restore();
    ctx.stroke_path(&head_path, g.lw, ink());
}

/// Draws eyes and eyebrows for all non-helmeted characters.
pub fn draw_eyes_and_brows(ctx: &mut DrawCtx, spec: &HeadCaseSpec, pose: &HeadCaseFramePose, g: &BustGeom) {
    if matches!(spec.id, HeadCaseId::Astro | HeadCaseId::Diver) { return; }
    let (r, lw) = (g.r, g.lw);
    let (eye_lon, eye_lat) = if spec.id == HeadCaseId::Catbot { (0.36, -0.06) } else { (0.32, -0.04) };

    for sgn in [-1.0_f32, 1.0] {
        let ep = g.proj(sgn * eye_lon, eye_lat, 1.01);
        if ep.z < 0.06 { continue; }
        ctx.save();
        ctx.mul_alpha(smoothstep(0.06, 0.24, ep.z));
        let wink = (spec.id == HeadCaseId::Kitsune && g.kitsune_mask_lift > 0.3 && sgn > 0.0)
            || (spec.id == HeadCaseId::Glitch && g.p_env > 0.25 && sgn < 0.0);

        match spec.id {
            HeadCaseId::Mecha => {
                let (ew, eh) = (r * 0.21 * ep.sx, if g.eyes_closed { r * 0.025 } else { r * 0.10 });
                let col = if g.p_env > 0.1 { rgb(108, 242, 255) } else { rgb(244, 182, 66) };
                ctx.stroke_and_fill_round_rect(ep.x - ew * 0.5, ep.y - eh * 0.5, ew, eh, eh * 0.45, Some(col), lw * 0.85, ink());
                let gc = if g.p_env > 0.1 { rgba(108, 242, 255, 0.45) } else { rgba(244, 182, 66, 0.34) };
                ctx.fill_radial_glow(ep.x, ep.y, r * 0.30, &[(0.0, gc), (1.0, rgba(0, 0, 0, 0.0))]);
            }
            HeadCaseId::Phantom => {
                let (ew, eh) = (r * 0.21 * ep.sx, if g.eyes_closed { r * 0.025 } else { r * 0.09 });
                let mut pb = PathBuilder::new();
                pb.move_to(ep.x - sgn * ew * 0.52, ep.y + eh * 0.42);
                pb.line_to(ep.x + sgn * ew * 0.56, ep.y - eh * 0.45);
                pb.quad_to(ep.x + sgn * ew * 0.25, ep.y + eh * 0.80, ep.x - sgn * ew * 0.52, ep.y + eh * 0.42);
                pb.close();
                if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(rgb(247, 244, 236)), lw * 0.55, ink()); }
            }
            HeadCaseId::Catbot => {
                let (ew, eh) = (r * 0.17 * ep.sx, if g.eyes_closed { r * 0.025 } else { r * 0.16 });
                ctx.stroke_and_fill_ellipse(ep.x, ep.y, ew, eh, 0.0, Some(rgb(235, 185, 71)), lw * 0.8, ink());
                if !g.eyes_closed {
                    let ps = if g.p_env > 0.1 { 1.72 } else { 1.0 };
                    ctx.fill_ellipse(ep.x + g.yaw * r * 0.03, ep.y + g.pitch * r * 0.02, r * 0.045 * ep.sx * ps, r * 0.10 * ps.min(1.3), 0.0, ink());
                    ctx.fill_circle(ep.x - r * 0.028, ep.y - r * 0.038, r * 0.03, rgb(255, 253, 247));
                }
            }
            HeadCaseId::Glitch => {
                ctx.stroke_and_fill_ellipse(ep.x, ep.y, r * 0.16 * ep.sx, r * 0.20, sgn * -0.14, Some(rgb(30, 27, 24)), lw * 0.7, ink());
                if g.eyes_closed || wink {
                    ctx.stroke_arc(ep.x, ep.y + r * 0.03, r * 0.075 * ep.sx, r * 0.075 * ep.sx, 0.0, PI * 1.15, PI * 1.85, lw * 0.95, rgb(247, 244, 236));
                } else {
                    ctx.fill_ellipse(ep.x + g.yaw * r * 0.025, ep.y + g.pitch * r * 0.02, r * 0.062 * ep.sx, r * 0.052, 0.0, rgb(247, 244, 236));
                }
            }
            HeadCaseId::Vinyl => {}
            _ if g.eyes_closed || wink || g.happy_squint => {
                if g.happy_squint || wink {
                    ctx.stroke_arc(ep.x, ep.y + r * 0.045, r * 0.095 * ep.sx, r * 0.095 * ep.sx, 0.0, PI * 1.10, PI * 1.90, lw * 1.02, ink());
                } else {
                    ctx.stroke_arc(ep.x, ep.y - r * 0.03, r * 0.088 * ep.sx, r * 0.088 * ep.sx, 0.0, 0.18, PI - 0.18, lw * 1.02, ink());
                }
            }
            HeadCaseId::Kitsune if g.kitsune_mask_lift <= 0.25 => {
                let mut pb = PathBuilder::new();
                pb.move_to(ep.x - sgn * r * 0.11 * ep.sx, ep.y + r * 0.03);
                pb.quad_to(ep.x, ep.y - r * 0.06, ep.x + sgn * r * 0.13 * ep.sx, ep.y - r * 0.04);
                pb.quad_to(ep.x, ep.y + r * 0.04, ep.x - sgn * r * 0.11 * ep.sx, ep.y + r * 0.03);
                pb.close();
                if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(ink()), lw * 0.5, ink()); }
            }
            HeadCaseId::Bodhidharma => {
                ctx.stroke_and_fill_ellipse(ep.x, ep.y, r * 0.155 * ep.sx, r * 0.145, 0.0, Some(rgb(250, 246, 238)), lw * 1.05, ink());
                let px = ep.x + (g.yaw * 0.055).clamp(-0.05, 0.05) * r * ep.sx;
                let py = ep.y + (g.pitch * 0.045).clamp(-0.04, 0.04) * r;
                ctx.fill_circle(px, py, r * 0.068, ink());
                ctx.fill_circle(px - r * 0.025, py - r * 0.025, r * 0.022, rgb(255, 253, 247));
            }
            _ => {
                let serene = matches!(spec.id, HeadCaseId::Shakya | HeadCaseId::Guanyin | HeadCaseId::Ksitigarbha);
                let wide = if spec.id == HeadCaseId::Alchemist && sgn > 0.0 { 1.28 }
                    else if matches!(spec.id, HeadCaseId::Sudhana | HeadCaseId::Ananda | HeadCaseId::Longnv) { 1.12 }
                    else if pose.notify { 1.15 } else { 1.0 };
                let ew = r * 0.095 * ep.sx * wide;
                let eh = r * if serene || spec.id == HeadCaseId::Turtle { 0.058 } else { 0.084 } * wide;
                let fill = if spec.id == HeadCaseId::Ronin && g.p_env > 0.1 { rgb(125, 242, 255) }
                    else if spec.id == HeadCaseId::Tiger && g.p_env > 0.1 { rgb(132, 240, 255) }
                    else if spec.id == HeadCaseId::Weituo && g.p_env > 0.1 { rgb(255, 224, 110) }
                    else if spec.id == HeadCaseId::Oracle && g.p_env > 0.1 { rgb(114, 255, 204) }
                    else { rgb(247, 244, 236) };
                ctx.stroke_and_fill_ellipse(ep.x, ep.y, ew, eh, 0.0, Some(fill), lw * 0.72, ink());
                let px = ep.x + (g.yaw * 0.040).clamp(-0.036, 0.036) * r * ep.sx;
                let py = ep.y + (g.pitch * 0.036).clamp(-0.028, 0.028) * r;
                ctx.fill_circle(px, py, r * 0.043 * wide.min(1.12), ink());
                if serene || spec.id == HeadCaseId::Turtle {
                    ctx.stroke_quad(ep.x - ew * 1.12, ep.y - eh * 0.25, ep.x, ep.y - eh * 0.82, ep.x + ew * 1.12, ep.y - eh * 0.25, lw * 0.92, ink());
                }
            }
        }

        // Eyebrows
        let skip_brow = spec.brow_kind == HeadCaseBrowKind::None
            || spec.id == HeadCaseId::Vinyl
            || (spec.id == HeadCaseId::Kitsune && g.kitsune_mask_lift <= 0.25);
        if !skip_brow {
            let bp = g.proj(sgn * eye_lon, eye_lat - if spec.id == HeadCaseId::Bodhidharma { 0.22 } else { 0.165 }, 1.02);
            let bw = r * if matches!(spec.id, HeadCaseId::Kasyapa | HeadCaseId::Bodhidharma) { 0.17 } else { 0.135 } * bp.sx;
            let tilt = if spec.brow_kind == HeadCaseBrowKind::Fierce || pose.failed || (spec.id == HeadCaseId::Tiger && g.p_env > 0.1) {
                sgn * 0.065 * r
            } else if spec.brow_kind == HeadCaseBrowKind::Suspicious {
                if sgn < 0.0 { -0.045 * r } else { 0.055 * r }
            } else if spec.brow_kind == HeadCaseBrowKind::Sly {
                sgn * -0.03 * r
            } else if spec.brow_kind == HeadCaseBrowKind::Quirky {
                if sgn > 0.0 { -0.065 * r } else { 0.03 * r }
            } else if matches!(spec.brow_kind, HeadCaseBrowKind::Gentle | HeadCaseBrowKind::Sleepy) {
                sgn * -0.035 * r
            } else { 0.0 };
            let lift = if pose.is_yawning() { -0.045 * r } else if pose.responded { -0.035 * r } else { 0.0 };
            let brow_col = if matches!(spec.id, HeadCaseId::Turtle | HeadCaseId::Kasyapa) { rgb(229, 224, 213) } else { rgb_arr(spec.hair_rgb) };
            let brow_w = lw * if matches!(spec.id, HeadCaseId::Kasyapa | HeadCaseId::Bodhidharma) { 2.1 }
                else if matches!(spec.brow_kind, HeadCaseBrowKind::Fierce | HeadCaseBrowKind::Bold) { 1.5 } else { 1.0 };
            ctx.stroke_quad(bp.x - bw, bp.y + lift - tilt, bp.x, bp.y + lift - r * 0.045, bp.x + bw, bp.y + lift + tilt, brow_w, brow_col);
            if spec.id == HeadCaseId::Kasyapa {
                ctx.stroke_quad(bp.x - bw, bp.y + lift - tilt, bp.x, bp.y + lift - r * 0.045, bp.x + bw, bp.y + lift + tilt, lw * 0.55, ink_soft());
            }
        }
        ctx.restore();
    }
}

/// Draws the 2.5D protruding 3/4 profile nose (with opaque skin fill when `|yaw| > 0.24`).
pub fn draw_profile_nose(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    if matches!(spec.id, HeadCaseId::Astro | HeadCaseId::Diver) || spec.nose_kind == HeadCaseNoseKind::None {
        return;
    }
    let (r, lw) = (g.r, g.lw);
    let n_top = g.proj(0.0, -0.04, 1.02);
    let tip_scale = if matches!(spec.nose_kind, HeadCaseNoseKind::Long | HeadCaseNoseKind::Sharp) { 1.28 } else { 1.21 };
    let n_tip = g.proj(0.0, 0.14, tip_scale);
    let n_bot = g.proj(0.0, 0.22, 1.02);
    if n_tip.z <= -0.15 { return; }

    if spec.nose_kind == HeadCaseNoseKind::Cat {
        let mut pb = PathBuilder::new();
        pb.move_to(n_tip.x - r * 0.065 * n_tip.sx, n_tip.y - r * 0.03);
        pb.line_to(n_tip.x + r * 0.065 * n_tip.sx, n_tip.y - r * 0.03);
        pb.line_to(n_tip.x, n_tip.y + r * 0.048);
        pb.close();
        if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(rgb(212, 138, 132)), lw * 0.75, ink()); }
        return;
    }

    if g.yaw.abs() > 0.24 {
        let mut fill_pb = PathBuilder::new();
        fill_pb.move_to(n_top.x, n_top.y);
        fill_pb.line_to(n_tip.x, n_tip.y);
        fill_pb.line_to(n_bot.x, n_bot.y);
        fill_pb.close();
        let fill_col = if spec.id == HeadCaseId::Kitsune && g.kitsune_mask_lift <= 0.25 {
            rgb(242, 236, 226)
        } else {
            rgb_arr(spec.skin_rgb)
        };
        if let Some(p) = fill_pb.finish() { ctx.fill_path(&p, fill_col); }
    }

    if matches!(spec.nose_kind, HeadCaseNoseKind::Bulb | HeadCaseNoseKind::Round | HeadCaseNoseKind::Broad) {
        let nr = r * if spec.nose_kind == HeadCaseNoseKind::Bulb { 0.105 } else { 0.08 };
        let dir = if g.yaw < 0.0 { -1.0 } else { 1.0 };
        ctx.stroke_quad(n_top.x, n_top.y, n_tip.x + dir * nr * 0.58, n_tip.y, n_bot.x, n_bot.y, lw * 0.92, ink());
    } else {
        let mut pb = PathBuilder::new();
        pb.move_to(n_top.x, n_top.y);
        pb.line_to(n_tip.x, n_tip.y);
        pb.line_to(n_bot.x, n_bot.y);
        if let Some(p) = pb.finish() { ctx.stroke_path(&p, lw * 0.92, ink()); }
    }

    if spec.id == HeadCaseId::Tiger {
        let ba = g.proj(0.0, 0.05, 1.12);
        ctx.save();
        ctx.translate(ba.x, ba.y);
        ctx.rotate(-0.12 + g.yaw * 0.15);
        ctx.stroke_and_fill_round_rect(-r * 0.18 * ba.sx, -r * 0.05, r * 0.36 * ba.sx, r * 0.10, r * 0.035, Some(rgb(239, 227, 203)), lw * 0.72, ink());
        ctx.restore();
    }
}

/// Draws expressive mouth variants (open yawn/roar, beaming grin, stern, `:3`, mecha grille, smile).
pub fn draw_mouth(ctx: &mut DrawCtx, spec: &HeadCaseSpec, pose: &HeadCaseFramePose, g: &BustGeom) {
    if matches!(spec.id, HeadCaseId::Astro | HeadCaseId::Diver | HeadCaseId::Glitch) { return; }
    let mp = g.proj(0.0, 0.45, 1.01);
    if mp.z <= 0.05 { return; }
    let (r, lw, mw, yawn) = (g.r, g.lw, g.r * 0.19 * mp.sx, pose.yawn_amt as f32);

    if yawn > 0.15 || (spec.id == HeadCaseId::Tiger && g.p_env > 0.15) {
        let open_k = yawn.max(if spec.id == HeadCaseId::Tiger { g.p_env } else { 0.0 });
        let (ox, oy) = (r * 0.13 * mp.sx * (0.6 + 0.48 * open_k), r * 0.16 * open_k);
        ctx.stroke_and_fill_ellipse(mp.x, mp.y + r * 0.02, ox, oy, 0.0, Some(rgb(42, 29, 27)), lw * 0.9, ink());
        if oy > r * 0.065 {
            ctx.fill_ellipse(mp.x, mp.y + oy * 0.52, ox * 0.60, oy * 0.35, 0.0, rgb(184, 91, 82));
        }
    } else if pose.responded || spec.id == HeadCaseId::Budai
        || (spec.id == HeadCaseId::Kasyapa && g.p_env > 0.18)
        || (spec.id == HeadCaseId::Chef && g.p_env > 0.15)
    {
        let drop = if spec.id == HeadCaseId::Budai { 0.28 } else { 0.23 };
        let mut pb = PathBuilder::new();
        pb.move_to(mp.x - mw * 1.15, mp.y - r * 0.02);
        pb.quad_to(mp.x, mp.y + r * drop, mp.x + mw * 1.15, mp.y - r * 0.02);
        pb.close();
        if let Some(p) = pb.finish() { ctx.stroke_and_fill(&p, Some(rgb(250, 247, 240)), lw * 0.85, ink()); }
    } else if pose.failed || matches!(spec.id, HeadCaseId::Phantom | HeadCaseId::Bodhidharma | HeadCaseId::Weituo) {
        ctx.stroke_quad(mp.x - mw * 0.72, mp.y + r * 0.02, mp.x, mp.y - r * 0.03, mp.x + mw * 0.72, mp.y + r * 0.02, lw * 0.92, ink());
    } else if spec.id == HeadCaseId::Catbot {
        ctx.stroke_arc(mp.x - r * 0.068 * mp.sx, mp.y - r * 0.04, r * 0.072, r * 0.072, 0.0, 0.1, PI - 0.1, lw * 0.9, ink());
        ctx.stroke_arc(mp.x + r * 0.068 * mp.sx, mp.y - r * 0.04, r * 0.072, r * 0.072, 0.0, 0.1, PI - 0.1, lw * 0.9, ink());
    } else if spec.id == HeadCaseId::Mecha {
        ctx.stroke_and_fill_round_rect(mp.x - mw * 0.95, mp.y - r * 0.055, mw * 1.9, r * 0.11, r * 0.04, Some(rgb(41, 50, 59)), lw * 0.8, ink());
        for i in -2..=2 {
            let gx = mp.x + (i as f32) * mw * 0.34;
            ctx.stroke_line(gx, mp.y - r * 0.045, gx, mp.y + r * 0.045, lw * 0.65, rgb(108, 122, 130));
        }
    } else {
        let curve = if (spec.id == HeadCaseId::Shakya && g.p_env > 0.1)
            || matches!(spec.id, HeadCaseId::Sudhana | HeadCaseId::Guanyin | HeadCaseId::Longnv)
        { 0.10 } else { 0.055 };
        let lift_r = if matches!(spec.id, HeadCaseId::Vimalakirti | HeadCaseId::Aviator) { r * 0.04 } else { 0.0 };
        ctx.stroke_quad(mp.x - mw * 0.74, mp.y, mp.x + r * 0.02, mp.y + r * curve, mp.x + mw * 0.84, mp.y - lift_r, lw * 0.92, ink());
    }
}
