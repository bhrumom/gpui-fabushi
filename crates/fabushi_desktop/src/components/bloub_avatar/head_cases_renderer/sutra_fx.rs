//! Ambient micro-FX and all 12 bespoke Buddhist Sutra click/emote power FX.

use std::f32::consts::PI;

use fabushi_ui_specs::avatar::{HeadCaseId, HeadCaseSpec};
use tiny_skia::PathBuilder;

use super::canvas::{
    ComicGlyph, DrawCtx, arc_path, ink, lerp, rgb, rgba, smoothstep,
};
use super::face_base::BustGeom;

/// Layer H: subtle continuous ambient micro-FX for Sutra characters.
pub(super) fn draw_sutra_ambient_fx(ctx: &mut DrawCtx, spec: &HeadCaseSpec, g: &BustGeom) {
    let r = g.r;
    match spec.id {
        HeadCaseId::Longnv => {
            // Gentle floating luminous sea-pearl mote near temple
            let ox = r * 1.05 + (g.time * 1.7 + g.phase).cos() * r * 0.08;
            let oy = -r * 0.52 + (g.time * 2.1 + g.phase).sin() * r * 0.14;
            ctx.fill_circle(ox, oy, r * 0.07, rgba(130, 224, 214, 0.36));
        }
        HeadCaseId::Guanyin => {
            let life = (g.time * 0.42 + g.phase).rem_euclid(1.0);
            ctx.fill_circle(
                r * 0.92,
                -r * (0.4 + life * 0.5),
                r * 0.055,
                rgba(98, 190, 176, (1.0 - life) * 0.38),
            );
        }
        _ => {}
    }
}

/// Layer H: all 12 bespoke Buddhist Sutra signature click/emote power FX.
pub(super) fn draw_sutra_power_fx(
    ctx: &mut DrawCtx,
    spec: &HeadCaseSpec,
    g: &BustGeom,
    show_bubbles: bool,
) {
    let (r, lw, p_t, p_env, time) = (g.r, g.lw, g.p_t, g.p_env, g.time);
    ctx.save();
    match spec.id {
        HeadCaseId::Shakya => {
            // 【拈花微笑】Delicate raised golden-pink lotus flower stem beside cheek
            let slide = smoothstep(0.0, 0.22, p_t) * (1.0 - smoothstep(0.78, 1.0, p_t));
            ctx.save();
            ctx.translate(r * 0.92, r * 0.28 + (1.0 - slide) * r * 0.72);
            ctx.rotate((time * 2.5).sin() * 0.08);
            ctx.mul_alpha(slide);
            ctx.stroke_quad(
                -r * 0.05,
                r * 0.65,
                r * 0.06,
                r * 0.15,
                0.0,
                -r * 0.28,
                lw * 1.3,
                rgb(83, 124, 78),
            );
            for (idx, ang) in [-0.65_f32, -0.32, 0.0, 0.32, 0.65].iter().enumerate() {
                ctx.save();
                ctx.translate(0.0, -r * 0.30);
                ctx.rotate(*ang);
                let col = if idx == 2 {
                    rgb(247, 210, 120)
                } else {
                    rgb(244, 196, 186)
                };
                ctx.stroke_and_fill_ellipse(
                    0.0,
                    -r * 0.18,
                    r * 0.095,
                    r * 0.22,
                    0.0,
                    Some(col),
                    lw * 0.75,
                    ink(),
                );
                ctx.restore();
            }
            ctx.restore();
            if show_bubbles {
                ctx.draw_comic_badge_dot(r * 0.72, -r * 1.62, r, lw, p_env, false, ComicGlyph::Spark);
            }
        }
        HeadCaseId::Guanyin => {
            // 【杨枝甘露】Celadon willow sprig sprinkling luminous aqua nectar dewdrops
            let slide = smoothstep(0.0, 0.20, p_t) * (1.0 - smoothstep(0.78, 1.0, p_t));
            ctx.save();
            ctx.mul_alpha(slide);
            ctx.translate(r * 0.92, -r * 0.10);
            ctx.rotate(-0.25 + (time * 4.5).sin() * 0.14);
            ctx.stroke_quad(
                -r * 0.10,
                r * 0.72,
                r * 0.12,
                r * 0.12,
                r * 0.04,
                -r * 0.42,
                lw * 1.2,
                rgb(75, 142, 118),
            );
            for i in 0..4 {
                let ly = r * (0.28 - (i as f32) * 0.20);
                let odd = i % 2 == 1;
                ctx.stroke_and_fill_ellipse(
                    r * if odd { 0.14 } else { -0.06 },
                    ly,
                    r * 0.12,
                    r * 0.045,
                    if odd { -0.5 } else { 0.6 },
                    Some(rgb(109, 184, 156)),
                    lw * 0.65,
                    ink(),
                );
            }
            ctx.restore();
            for i in 0..5 {
                let dp = (p_t * 1.6 + (i as f32) * 0.19).rem_euclid(1.0);
                let dx = r * (-0.75 + (i as f32) * 0.36);
                let dy = -r * 0.95 + dp * r * 1.45;
                ctx.fill_circle(dx, dy, r * 0.055, rgba(92, 214, 198, (1.0 - dp) * p_env));
            }
            if show_bubbles {
                ctx.draw_comic_badge_dot(0.0, -r * 1.68, r, lw, p_env, false, ComicGlyph::Spark);
            }
        }
        HeadCaseId::Manjushri => {
            // 【慧剑斩惑】Golden wisdom sword slash arc + floating blue lotus bud
            let sw = smoothstep(0.05, 0.30, p_t);
            let fade = 1.0 - smoothstep(0.55, 0.92, p_t);
            ctx.save();
            ctx.mul_alpha(fade);
            let end_x = lerp(r * 1.38, -r * 1.35, sw);
            ctx.stroke_quad(
                r * 1.38,
                -r * 0.95,
                r * 0.25,
                -r * 0.15,
                end_x,
                r * 0.42,
                lw * 3.2 * fade.max(0.1),
                rgb(230, 178, 60),
            );
            ctx.stroke_quad(
                r * 1.38,
                -r * 0.95,
                r * 0.25,
                -r * 0.15,
                end_x,
                r * 0.42,
                lw * 1.05,
                rgb(255, 253, 242),
            );
            ctx.restore();
            ctx.save();
            ctx.mul_alpha(p_env);
            ctx.translate(-r * 1.05, -r * 0.55 + (time * 3.5).sin() * r * 0.08);
            for ang in [-0.45_f32, 0.0, 0.45] {
                ctx.save();
                ctx.rotate(ang);
                ctx.stroke_and_fill_ellipse(
                    0.0,
                    -r * 0.12,
                    r * 0.08,
                    r * 0.18,
                    0.0,
                    Some(rgb(82, 140, 196)),
                    lw * 0.7,
                    ink(),
                );
                ctx.restore();
            }
            ctx.restore();
            if show_bubbles {
                ctx.draw_comic_badge_dot(0.0, -r * 1.72, r, lw, p_env, true, ComicGlyph::Bars);
            }
        }
        HeadCaseId::Vimalakirti => {
            // 【一默如雷 · 天女散花】Thunderous silence lightning crackles + 7 falling petals
            if show_bubbles {
                ctx.draw_comic_badge_dot(r * 0.25, -r * 1.68, r, lw, p_env, false, ComicGlyph::Ellipsis);
            }
            ctx.save();
            ctx.mul_alpha(p_env * 0.78);
            for sgn in [-1.0_f32, 1.0] {
                let mut pb = PathBuilder::new();
                pb.move_to(sgn * r * 0.78, -r * 1.56);
                pb.line_to(sgn * r * 0.98, -r * 1.46);
                pb.line_to(sgn * r * 0.88, -r * 1.36);
                pb.line_to(sgn * r * 1.10, -r * 1.24);
                if let Some(p) = pb.finish() {
                    ctx.stroke_path(&p, lw, rgb(201, 150, 58));
                }
            }
            ctx.restore();
            let p_cols = [
                [232_u8, 122, 112],
                [242, 192, 184],
                [234, 181, 82],
                [229, 138, 154],
            ];
            for i in 0..7 {
                let life = (p_t * 1.35 + (i as f32) * 0.14).rem_euclid(1.0);
                let px = r * (-1.15 + (i as f32) * 0.38) + (life * 7.0 + i as f32).sin() * r * 0.18;
                let py = -r * 1.28 + life * r * 2.35;
                let a = (p_env * (1.0 - (life - 0.5).abs() * 1.4)).clamp(0.0, 1.0);
                let c = p_cols[i % p_cols.len()];
                ctx.fill_ellipse(
                    px,
                    py,
                    r * 0.095,
                    r * 0.05,
                    life * 5.0 + i as f32,
                    rgba(c[0], c[1], c[2], a),
                );
            }
        }
        HeadCaseId::Ksitigarbha => {
            // 【明珠照幽】Radiant warm Cintamani pearl orb floating beside cheek
            let ox = r * 0.96;
            let oy = -r * 0.42 + (time * 3.2).sin() * r * 0.08;
            ctx.save();
            ctx.mul_alpha(p_env);
            ctx.fill_radial_glow(
                ox,
                oy,
                r * 0.65,
                &[
                    (0.0, rgba(255, 240, 178, 0.95)),
                    (0.42, rgba(240, 192, 86, 0.42)),
                    (1.0, rgba(240, 192, 86, 0.0)),
                ],
            );
            ctx.stroke_and_fill_circle(
                ox,
                oy,
                r * 0.22,
                Some(rgb(255, 248, 220)),
                lw * 0.9,
                rgb(201, 150, 58),
            );
            ctx.restore();
            if show_bubbles {
                ctx.draw_comic_badge_dot(0.0, -r * 1.62, r, lw, p_env, false, ComicGlyph::Spark);
            }
        }
        HeadCaseId::Ananda => {
            // 【如是我闻】Miniature antique sutra scroll unfurling above head
            let open_w = r * 1.05 * smoothstep(0.02, 0.22, p_t);
            let sy = -r * 1.54;
            ctx.save();
            ctx.mul_alpha(p_env);
            if open_w > r * 0.04 {
                ctx.fill_rect(-open_w, sy - r * 0.19, open_w * 2.0, r * 0.38, rgb(244, 236, 218));
                ctx.stroke_rect(
                    -open_w,
                    sy - r * 0.19,
                    open_w * 2.0,
                    r * 0.38,
                    lw * 0.85,
                    ink(),
                );
                let mut x = -open_w + r * 0.16;
                while x < open_w - r * 0.12 {
                    ctx.stroke_line(
                        x,
                        sy - r * 0.11,
                        x,
                        sy + r * 0.11,
                        lw * 0.7,
                        rgba(31, 27, 23, 0.58),
                    );
                    x += r * 0.20;
                }
            }
            for sgn in [-1.0_f32, 1.0] {
                ctx.stroke_and_fill_round_rect(
                    sgn * open_w - r * 0.07,
                    sy - r * 0.25,
                    r * 0.14,
                    r * 0.50,
                    r * 0.04,
                    Some(rgb(140, 94, 54)),
                    lw * 0.8,
                    ink(),
                );
            }
            ctx.restore();
            if show_bubbles {
                ctx.draw_comic_badge_dot(0.0, -r * 1.96, r, lw, p_env, true, ComicGlyph::Bars);
            }
        }
        HeadCaseId::Kasyapa => {
            // 【破颜微笑】Single golden lotus petal floating across face
            let px = lerp(-r * 1.15, r * 1.15, p_t);
            let py = -r * 0.55 + (p_t * 8.0).sin() * r * 0.18;
            ctx.save();
            ctx.mul_alpha(p_env);
            ctx.translate(px, py);
            ctx.rotate(p_t * 3.5);
            ctx.stroke_and_fill_ellipse(
                0.0,
                0.0,
                r * 0.16,
                r * 0.09,
                0.0,
                Some(rgb(242, 198, 94)),
                lw * 0.75,
                ink(),
            );
            ctx.restore();
            if show_bubbles {
                ctx.draw_comic_badge_dot(0.0, -r * 1.62, r, lw, p_env, false, ComicGlyph::Exclaim);
            }
        }
        HeadCaseId::Sudhana => {
            // 【五十三参】Pilgrim's sparkling compass star-arc over twin buns
            ctx.save();
            ctx.mul_alpha(p_env);
            let dash = (r * 0.10).max(2.0);
            if let Some(arc) = arc_path(0.0, -r * 0.85, r * 0.88, r * 0.88, 0.0, PI * 1.15, PI * 1.85)
            {
                ctx.stroke_path_dashed(&arc, lw * 0.85, rgb(201, 75, 62), &[dash, dash]);
            }
            for i in 0..5 {
                let a = lerp(PI * 1.18, PI * 1.82, (i as f32) / 4.0);
                let (sa, ca) = a.sin_cos();
                let sx = ca * r * 0.88;
                let sy = -r * 0.85 + sa * r * 0.88;
                ctx.stroke_and_fill_circle(
                    sx,
                    sy,
                    r * if i == 2 { 0.085 } else { 0.055 },
                    Some(rgb(242, 206, 94)),
                    lw * 0.65,
                    ink(),
                );
            }
            ctx.restore();
            if show_bubbles {
                ctx.draw_comic_badge_dot(0.0, -r * 1.78, r, lw, p_env, false, ComicGlyph::Exclaim);
            }
        }
        HeadCaseId::Bodhidharma => {
            // 【一苇渡江】Swirling ink river waves + gliding emerald reed leaf (一苇)
            ctx.save();
            ctx.mul_alpha(p_env);
            let wave_step = r * 0.42;
            let scroll = (time * wave_step * 2.2).rem_euclid(wave_step);
            for row in 0..2 {
                let wy = r * (0.98 + (row as f32) * 0.18);
                let mut pb = PathBuilder::new();
                for i in -3..=3 {
                    let wx = (i as f32) * wave_step + scroll;
                    if i == -3 {
                        pb.move_to(wx, wy);
                    } else {
                        pb.quad_to(wx - r * 0.21, wy - r * 0.12, wx, wy);
                    }
                }
                if let Some(p) = pb.finish() {
                    ctx.stroke_path(&p, lw * 1.2, rgb(75, 140, 166));
                }
            }
            let rx2 = lerp(-r * 0.35, r * 0.35, (p_t * PI).sin());
            let mut reed = PathBuilder::new();
            reed.move_to(rx2 - r * 0.82, r * 0.94);
            reed.quad_to(rx2, r * 0.78, rx2 + r * 0.82, r * 0.92);
            reed.quad_to(rx2, r * 1.02, rx2 - r * 0.82, r * 0.94);
            reed.close();
            if let Some(p) = reed.finish() {
                ctx.stroke_and_fill(&p, Some(rgb(93, 155, 104)), lw * 0.85, ink());
            }
            ctx.restore();
            if show_bubbles {
                ctx.draw_comic_badge_dot(0.0, -r * 1.66, r, lw, p_env, true, ComicGlyph::Bars);
            }
        }
        HeadCaseId::Budai => {
            // 【布袋乾坤】Burst of golden coin, longevity peach, cloud & star popping out of sack
            ctx.save();
            ctx.mul_alpha(p_env);
            let items: [(f32, f32, [u8; 3], u8); 4] = [
                (-1.15, -0.65, [242, 202, 82], 0),  // coin
                (-0.78, -1.12, [242, 152, 142], 1), // peach
                (-1.32, -0.15, [250, 246, 238], 2), // cloud
                (-0.45, -1.32, [242, 202, 82], 3),  // star
            ];
            for (i, &(dx, dy, col, kind)) in items.iter().enumerate() {
                let fi = i as f32;
                let pop = smoothstep(0.05 + fi * 0.05, 0.35 + fi * 0.05, p_t);
                let ix = dx * r * pop;
                let iy = dy * r * pop - (time * 4.0 + fi).sin() * r * 0.08;
                let c = rgb(col[0], col[1], col[2]);
                match kind {
                    0 => {
                        ctx.stroke_and_fill_circle(ix, iy, r * 0.15, Some(c), lw * 0.75, ink());
                        ctx.stroke_rect(ix - r * 0.045, iy - r * 0.045, r * 0.09, r * 0.09, lw * 0.7, ink());
                    }
                    1 => {
                        ctx.stroke_and_fill_circle(ix, iy, r * 0.16, Some(c), lw * 0.75, ink());
                        ctx.stroke_and_fill_ellipse(
                            ix + r * 0.12,
                            iy + r * 0.08,
                            r * 0.09,
                            r * 0.05,
                            -0.5,
                            Some(rgb(108, 162, 86)),
                            lw * 0.6,
                            ink(),
                        );
                    }
                    _ => {
                        ctx.stroke_and_fill_circle(ix, iy, r * 0.12, Some(c), lw * 0.7, ink());
                    }
                }
            }
            ctx.restore();
            if show_bubbles {
                ctx.draw_comic_badge_dot(r * 0.18, -r * 1.62, r, lw, p_env, false, ComicGlyph::Exclaim);
            }
        }
        HeadCaseId::Weituo => {
            // 【降魔宝杵】Golden Vajra Pestle rising vertically beside shoulder with white-gold sparks
            let slide = smoothstep(0.0, 0.22, p_t) * (1.0 - smoothstep(0.78, 1.0, p_t));
            ctx.save();
            ctx.translate(r * 1.12, -r * 0.12 + (1.0 - slide) * r * 0.75);
            ctx.mul_alpha(slide);
            ctx.stroke_and_fill_round_rect(
                -r * 0.07,
                -r * 0.85,
                r * 0.14,
                r * 1.60,
                r * 0.05,
                Some(rgb(228, 186, 84)),
                lw * 0.9,
                ink(),
            );
            for sgn in [-1.0_f32, 1.0] {
                let mut prong = PathBuilder::new();
                prong.move_to(-r * 0.18, sgn * r * 0.52);
                prong.line_to(0.0, sgn * r * 1.05);
                prong.line_to(r * 0.18, sgn * r * 0.52);
                prong.close();
                if let Some(p) = prong.finish() {
                    ctx.stroke_and_fill(&p, Some(rgb(242, 214, 120)), lw * 0.85, ink());
                }
            }
            for i in 0..4 {
                let a = time * 8.0 + (i as f32) * 1.57;
                let (sa, ca) = a.sin_cos();
                ctx.stroke_line(
                    ca * r * 0.18,
                    -r * 0.92 + sa * r * 0.18,
                    ca * r * 0.40,
                    -r * 0.92 + sa * r * 0.40,
                    lw * 1.1,
                    rgb(255, 253, 240),
                );
            }
            ctx.restore();
        }
        HeadCaseId::Longnv => {
            // 【龙女献珠】Radiant rainbow-tinted Mani Dragon Pearl + 4-point star glint
            let ox = r * 0.95;
            let oy = -r * 0.52 + (time * 3.8).sin() * r * 0.08;
            ctx.save();
            ctx.mul_alpha(p_env);
            ctx.fill_radial_glow(
                ox,
                oy,
                r * 0.62,
                &[
                    (0.0, rgba(255, 255, 250, 0.98)),
                    (0.38, rgba(116, 232, 224, 0.55)),
                    (0.72, rgba(242, 166, 198, 0.30)),
                    (1.0, rgba(116, 232, 224, 0.0)),
                ],
            );
            ctx.stroke_and_fill_circle(
                ox,
                oy,
                r * 0.21,
                Some(rgb(255, 253, 247)),
                lw * 0.9,
                rgb(78, 184, 178),
            );
            ctx.stroke_line(ox - r * 0.34, oy, ox + r * 0.34, oy, lw * 0.9, rgb(232, 184, 75));
            ctx.stroke_line(ox, oy - r * 0.34, ox, oy + r * 0.34, lw * 0.9, rgb(232, 184, 75));
            ctx.restore();
            if show_bubbles {
                ctx.draw_comic_badge_dot(0.0, -r * 1.66, r, lw, p_env, false, ComicGlyph::Exclaim);
            }
        }
        _ => {}
    }
    ctx.restore();
}
