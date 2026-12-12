//! Pure-Rust RGBA Compositor for Fabushi Candy Vinyl 3D-SDF Avatars
//! (Glossy Balloon Vinyl + Iridescent Soap-Bubble Bursts + 3D Glossy Obsidian Bead Eyes).

use image::{Rgba, RgbaImage};

use super::prism_candy::{CandyColorId, CandyFinish, shade_candy_vinyl_buffer};
use super::prism_catalog::PRISM_SAFE_MARGIN;
use super::prism_motion::{
    PrismAccentKind, PrismFramePose, PrismMotionInput, sample_prism_pose,
};
use super::prism_render::{
    EyeKind, blend_over_pixel, blend_under_pixel, eval_eye_sdf, face_eye_defs, sample_bilinear,
};
use super::prism_sdf::PrismNormalSprite;
use super::prism_shader::{clamp01, mix_f, smoothstep};

const BUBBLE_POP_RGB: [[u8; 3]; 6] = [
    [255, 242, 102],
    [200, 174, 255],
    [88, 242, 222],
    [255, 166, 206],
    [138, 216, 255],
    [255, 255, 255],
];

/// Composites floating pastel soap-bubble pops behind the body (`destination-over`).
fn draw_soap_bubbles_under(img: &mut RgbaImage, bt: f32, seed: u32, scale: f32, origin: f32) {
    let alpha = (bt / 0.08).min(1.0) * ((1.70 - bt) / 0.50).clamp(0.0, 1.0);
    if alpha <= 0.01 {
        return;
    }
    let drag = 2.2_f32;
    let flight = (1.0 - (-drag * bt).exp()) / drag;
    let rise = -24.0 * bt;
    let mut s = seed;
    let mut next_rng = || -> f32 {
        s = s.wrapping_add(0x6D2B_79F5);
        let mut t = (s ^ (s >> 15)).wrapping_mul(1 | s);
        t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
        ((t ^ (t >> 14)) as f32) / 4_294_967_296.0
    };
    for i in 0..14 {
        let angle = -std::f32::consts::FRAC_PI_2 + (next_rng() * 2.0 - 1.0) * 1.45;
        let speed = 74.0 + next_rng() * 54.0;
        let vx = 50.0 + angle.cos() * speed * flight + (bt * 5.0 + i as f32).sin() * 3.2;
        let vy = 46.0 + angle.sin() * speed * flight + rise;
        let r_px = (3.0 + next_rng() * 3.8) * scale;
        let cx = origin + vx * scale;
        let cy = origin + vy * scale;
        let tint = BUBBLE_POP_RGB[i % BUBBLE_POP_RGB.len()];
        let ri = (r_px + 1.5).ceil() as i32;
        for py in (cy.floor() as i32 - ri)..=(cy.ceil() as i32 + ri) {
            let dy = (py as f32 + 0.5 - cy) / r_px.max(0.5);
            for px in (cx.floor() as i32 - ri)..=(cx.ceil() as i32 + ri) {
                let dx = (px as f32 + 0.5 - cx) / r_px.max(0.5);
                let dist = dx.hypot(dy);
                let edge_cov = clamp01(0.5 - (dist - 1.0) * r_px.max(0.5));
                if edge_cov <= 0.01 {
                    continue;
                }
                let rim = smoothstep(0.45, 0.96, dist);
                let hl = clamp01(1.0 - ((dx + 0.34) / 0.36).hypot((dy + 0.34) / 0.36));
                let col = [
                    mix_f(f32::from(tint[0]), 255.0, (rim * 0.55 + hl * 0.90).clamp(0.0, 1.0))
                        .round() as u8,
                    mix_f(f32::from(tint[1]), 255.0, (rim * 0.55 + hl * 0.90).clamp(0.0, 1.0))
                        .round() as u8,
                    mix_f(f32::from(tint[2]), 255.0, (rim * 0.55 + hl * 0.90).clamp(0.0, 1.0))
                        .round() as u8,
                ];
                let bubble_a = alpha * edge_cov * (0.28 + rim * 0.54 + hl * 0.45).clamp(0.0, 0.92);
                blend_under_pixel(img, px, py, col, bubble_a);
            }
        }
    }
}

fn seg_dist(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len2 = abx * abx + aby * aby;
    let t = if len2 > 1e-6 {
        (((px - ax) * abx + (py - ay) * aby) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (px - (ax + abx * t)).hypot(py - (ay + aby * t))
}

fn draw_candy_accent_over(
    img: &mut RgbaImage,
    kind: PrismAccentKind,
    t: f32,
    pose_x: f32,
    pose_y: f32,
    color: CandyColorId,
    scale: f32,
    origin: f32,
) {
    let pal = color.spec();
    let accent_rgb = [
        mix_f(pal.mid[0], pal.light[0], 0.35).round().clamp(0.0, 255.0) as u8,
        mix_f(pal.mid[1], pal.light[1], 0.35).round().clamp(0.0, 255.0) as u8,
        mix_f(pal.mid[2], pal.light[2], 0.35).round().clamp(0.0, 255.0) as u8,
    ];
    let to_px = |vx: f32, vy: f32| -> (f32, f32) {
        (
            origin + (vx + pose_x * 0.5) * scale,
            origin + (vy + pose_y * 0.5) * scale,
        )
    };
    let wave = |v: f32| 0.5 - 0.5 * (v * std::f32::consts::TAU).cos();

    match kind {
        PrismAccentKind::None => {}
        PrismAccentKind::Dots => {
            let dots = [(86.0_f32, 19.0_f32, 2.7_f32), (94.0, 13.0, 3.4), (103.0, 7.0, 4.1)];
            for (i, &(x, y, r)) in dots.iter().enumerate() {
                let ph = (t - i as f32 * 0.24).rem_euclid(1.5);
                let k = if ph < 0.9 { wave(ph / 0.9) } else { 0.0 };
                let a = (0.40 + 0.60 * k).clamp(0.0, 1.0);
                let (cx, cy) = to_px(x, y - k * 1.5);
                let r_px = r * (0.9 + 0.15 * k) * scale;
                let ri = (r_px + 1.5).ceil() as i32;
                for py in (cy as i32 - ri)..=(cy as i32 + ri) {
                    for px in (cx as i32 - ri)..=(cx as i32 + ri) {
                        let d = (px as f32 + 0.5 - cx).hypot(py as f32 + 0.5 - cy) - r_px;
                        let cov = clamp01(0.5 - d);
                        if cov > 0.01 {
                            blend_over_pixel(img, px, py, accent_rgb, a * cov);
                        }
                    }
                }
            }
        }
        PrismAccentKind::Zzz => {
            let stroke = (1.35 * scale).max(0.9);
            for i in 0..2 {
                let ph = (t / 2.6 - i as f32 * 0.5).rem_euclid(1.0);
                let sz = (6.2 + ph * 4.2) * scale;
                let (x, y) = to_px(82.0 + ph * 8.0, 18.0 - ph * 14.0);
                let a = (ph * std::f32::consts::PI).sin().max(0.18) * 0.88;
                let segs = [
                    (x, y, x + sz, y),
                    (x + sz, y, x, y + sz),
                    (x, y + sz, x + sz, y + sz),
                ];
                for py in ((y - stroke - 1.5).floor() as i32)..=((y + sz + stroke + 1.5).ceil() as i32)
                {
                    for px in
                        ((x - stroke - 1.5).floor() as i32)..=((x + sz + stroke + 1.5).ceil() as i32)
                    {
                        let mut d = f32::INFINITY;
                        for &(ax, ay, bx, by) in &segs {
                            d = d.min(seg_dist(px as f32 + 0.5, py as f32 + 0.5, ax, ay, bx, by));
                        }
                        let cov = clamp01(0.5 - (d - stroke));
                        if cov > 0.01 {
                            blend_over_pixel(img, px, py, accent_rgb, a * cov);
                        }
                    }
                }
            }
        }
        PrismAccentKind::Sparkle => {
            let k = (t.rem_euclid(1.4) / 1.1).min(1.0);
            let ease = 1.0 - (1.0 - k).powi(3);
            for i in 0..5 {
                let ang = -std::f32::consts::FRAC_PI_2 + (i as f32 - 2.0) * 0.62;
                let reach = 38.0 + 16.0 * ease;
                let (cx, cy) = to_px(50.0 + ang.cos() * reach, 48.0 + ang.sin() * reach * 0.85);
                let r = (if i % 2 == 1 { 4.0 } else { 5.4 })
                    * ((k * 1.3).min(1.0) * std::f32::consts::PI).sin().max(0.35)
                    * scale;
                if r <= 0.5 {
                    continue;
                }
                let r_i = (r + 1.5).ceil() as i32;
                for py in (cy as i32 - r_i)..=(cy as i32 + r_i) {
                    for px in (cx as i32 - r_i)..=(cx as i32 + r_i) {
                        let dx = (px as f32 + 0.5 - cx).abs();
                        let dy = (py as f32 + 0.5 - cy).abs();
                        let d = (dx.sqrt() + dy.sqrt()) - r.sqrt();
                        let cov = clamp01(0.5 - d * r.sqrt() * 0.9);
                        if cov > 0.01 {
                            blend_over_pixel(img, px, py, accent_rgb, 0.94 * cov);
                        }
                    }
                }
            }
        }
    }
}

/// Composites a complete Fabushi Candy Vinyl avatar frame into a `pixel_size × pixel_size` `RgbaImage`.
///
/// Compositing order:
/// 1. Shaded 3D-SDF glossy inflated candy balloon body with affine squash/roll/spin transform.
/// 2. Pastel soap-bubble pop burst behind the body (`destination-over`).
/// 3. 3D Glossy Obsidian Bead Eyes (colored socket AO + midnight-indigo dome gradient
///    + crisp liquid-white vertical pill catchlight + lower-right pearl glint).
/// 4. State accents (`dots`, `z`, `sparkle`) over top (`source-over`).
pub fn composite_candy_rgba(
    sprite: &PrismNormalSprite,
    pose: &PrismFramePose,
    color: CandyColorId,
    finish: CandyFinish,
    pixel_size: u32,
) -> RgbaImage {
    let sz = pixel_size.clamp(16, 512);
    let mut img = RgbaImage::new(sz, sz);

    let shaded = shade_candy_vinyl_buffer(
        sprite,
        color,
        finish,
        pose.phase_shift,
        pose.tilt_x,
        pose.tilt_y,
    );
    let pal = color.spec();
    let ao_rgb = [
        (pal.shadow[0] * 0.68).round().clamp(0.0, 255.0) as u8,
        (pal.shadow[1] * 0.68).round().clamp(0.0, 255.0) as u8,
        (pal.shadow[2] * 0.72).round().clamp(0.0, 255.0) as u8,
    ];

    let span = 100.0 * (1.0 + 2.0 * PRISM_SAFE_MARGIN);
    let scale = sz as f32 / span;
    let origin = PRISM_SAFE_MARGIN * 100.0 * scale;

    let sy = 1.0 - pose.squash.clamp(-0.35, 0.35);
    let cos_spin = pose.spin_rad.cos();
    let sx = (1.0 / sy) * cos_spin.abs().max(0.14);
    let facing_back = cos_spin < 0.0;
    let roll_rad = pose.roll_deg * (std::f32::consts::PI / 180.0);
    let (sin_r, cos_r) = roll_rad.sin_cos();

    let inv_sx = 1.0 / sx;
    let inv_sy = 1.0 / sy;
    let pivot_x = 50.0 + pose.x;
    let pivot_y = 92.0 + pose.y;
    let sprite_res = sprite.res as usize;
    let sprite_scale = sprite.res as f32 / 100.0;

    // 1. Blit transformed shaded 3D Candy Vinyl body.
    for py in 0..sz {
        let vy = (py as f32 + 0.5 - origin) / scale;
        let dy = vy - pivot_y;
        for px in 0..sz {
            let vx = (px as f32 + 0.5 - origin) / scale;
            let dx = vx - pivot_x;
            let rx = dx * cos_r + dy * sin_r;
            let ry = -dx * sin_r + dy * cos_r;
            let lx = rx * inv_sx + 50.0;
            let ly = ry * inv_sy + 92.0;
            if lx < -1.0 || ly < -1.0 || lx > 101.0 || ly > 101.0 {
                continue;
            }
            let sample = sample_bilinear(
                &shaded,
                sprite_res,
                lx * sprite_scale - 0.5,
                ly * sprite_scale - 0.5,
            );
            if sample[3] > 0.004 {
                img.put_pixel(
                    px,
                    py,
                    Rgba([
                        sample[0].round().clamp(0.0, 255.0) as u8,
                        sample[1].round().clamp(0.0, 255.0) as u8,
                        sample[2].round().clamp(0.0, 255.0) as u8,
                        (sample[3] * 255.0).round().clamp(0.0, 255.0) as u8,
                    ]),
                );
            }
        }
    }

    // 2. Iridescent soap-bubble bursts behind the body (destination-over).
    if let Some(bt) = pose.confetti_t {
        draw_soap_bubbles_under(&mut img, bt, pose.confetti_seed, scale, origin);
    }

    // 3. 3D Glossy Obsidian Bead Eyes (socket AO + midnight dome + crisp white catchlight).
    if !facing_back {
        let eye_defs = face_eye_defs(pose.face);
        let aa_width = (1.10 / scale).max(0.32);
        for (idx, eye) in sprite.eyes.iter().enumerate() {
            let ew = eye.w * 1.06;
            let eh = eye.h * 0.99;
            let ex = eye.cx + pose.gaze_x * 0.65;
            let ey = eye.cy + pose.gaze_y * 0.65;
            let (sn_e, cs_e) = eye.tilt.sin_cos();
            let side = if idx == 0 { -1.0 } else { 1.0 };
            let kind = eye_defs[idx];
            let is_capsule = matches!(kind, EyeKind::Capsule { .. });
            let mx = (ex - 50.0) * sx;
            let my = (ey - 92.0) * sy;
            let world_ex = pivot_x + mx * cos_r - my * sin_r;
            let world_ey = pivot_y + mx * sin_r + my * cos_r;
            let cx_px = origin + world_ex * scale;
            let cy_px = origin + world_ey * scale;
            let half_bound = ((ew.max(eh) * 0.92 * sx.max(sy) + 3.5) * scale).ceil() as i32;
            let x0 = (cx_px.floor() as i32 - half_bound).max(0) as u32;
            let x1 = (cx_px.ceil() as i32 + half_bound).min(sz as i32 - 1) as u32;
            let y0 = (cy_px.floor() as i32 - half_bound).max(0) as u32;
            let y1 = (cy_px.ceil() as i32 + half_bound).min(sz as i32 - 1) as u32;

            for py in y0..=y1 {
                let vy = (py as f32 + 0.5 - origin) / scale;
                let dy = vy - pivot_y;
                for px in x0..=x1 {
                    let cur = img.get_pixel(px, py).0;
                    if cur[3] < 24 {
                        continue;
                    }
                    let vx = (px as f32 + 0.5 - origin) / scale;
                    let dx = vx - pivot_x;
                    let rx = dx * cos_r + dy * sin_r;
                    let ry = -dx * sin_r + dy * cos_r;
                    let lx = rx * inv_sx + 50.0 - ex;
                    let ly = ry * inv_sy + 92.0 - ey;
                    let elx = lx * cs_e + ly * sn_e;
                    let ely = -lx * sn_e + ly * cs_e;

                    // Soft colored socket depression shadow
                    let d_ao = eval_eye_sdf(
                        kind,
                        ew,
                        eh,
                        side,
                        pose.blink_closed,
                        elx - 0.55,
                        ely - 0.95,
                    ) - 0.70;
                    let ao_cov = clamp01(0.5 - d_ao / (aa_width * 2.0)) * 0.42;
                    if ao_cov > 0.005 {
                        blend_over_pixel(&mut img, px as i32, py as i32, ao_rgb, ao_cov);
                    }

                    // 3D midnight-obsidian bead eye
                    let d = eval_eye_sdf(kind, ew, eh, side, pose.blink_closed, elx, ely);
                    let cov = clamp01(0.5 - d / aa_width);
                    if cov > 0.002 {
                        let nx_e = (elx / (ew * 0.55).max(0.5)).clamp(-1.5, 1.5);
                        let ny_e = (ely / (eh * 0.55).max(0.5)).clamp(-1.5, 1.5);
                        let dome = clamp01(0.50 + nx_e * 0.30 + ny_e * 0.42);
                        let (mut er, mut eg, mut eb) = if dome < 0.55 {
                            let t = dome / 0.55;
                            (
                                mix_f(16.0, 27.0, t),
                                mix_f(19.0, 33.0, t),
                                mix_f(37.0, 60.0, t),
                            )
                        } else {
                            let t = (dome - 0.55) / 0.45;
                            (
                                mix_f(27.0, 60.0, t),
                                mix_f(33.0, 70.0, t),
                                mix_f(60.0, 114.0, t),
                            )
                        };

                        if is_capsule && pose.blink_closed < 0.72 {
                            let spec_aa = (0.65 / scale).max(0.25);
                            // Crisp upper-left vertical liquid-white pill catchlight
                            let hl_rx = (ew * 0.14).max(0.70);
                            let hl_ry = (eh * 0.22).max(1.10);
                            let hl_dx = elx + ew * 0.21;
                            let hl_dy = ely + eh * 0.18;
                            let d_hl = (hl_dx / hl_rx).hypot(hl_dy / hl_ry) - 1.0;
                            let hl = clamp01(0.5 - d_hl * hl_rx / spec_aa) * 0.96;
                            er = mix_f(er, 255.0, hl);
                            eg = mix_f(eg, 255.0, hl);
                            eb = mix_f(eb, 255.0, hl);

                            // Soft lower-right pearl glint
                            let gl_rx = (ew * 0.11).max(0.50);
                            let gl_ry = (eh * 0.09).max(0.58);
                            let gl_dx = elx - ew * 0.21;
                            let gl_dy = ely - eh * 0.27;
                            let d_gl = (gl_dx / gl_rx).hypot(gl_dy / gl_ry) - 1.0;
                            let gl = clamp01(0.5 - d_gl * gl_rx / (spec_aa * 1.15)) * 0.54;
                            er = mix_f(er, 218.0, gl);
                            eg = mix_f(eg, 236.0, gl);
                            eb = mix_f(eb, 255.0, gl);
                        } else {
                            // Glossy top sheen on stroke eyes (^ ^ / asleep / dizzy)
                            let sheen = smoothstep(0.15, -0.55, ny_e) * 0.30;
                            er = mix_f(er, 255.0, sheen);
                            eg = mix_f(eg, 255.0, sheen);
                            eb = mix_f(eb, 255.0, sheen);
                        }

                        let eye_col = [
                            er.round().clamp(0.0, 255.0) as u8,
                            eg.round().clamp(0.0, 255.0) as u8,
                            eb.round().clamp(0.0, 255.0) as u8,
                        ];
                        blend_over_pixel(&mut img, px as i32, py as i32, eye_col, cov);
                    }
                }
            }
        }
    }

    // 4. Candy-tinted state accents over top when large enough to read cleanly.
    if sz >= 36 && pose.accent != PrismAccentKind::None {
        draw_candy_accent_over(
            &mut img,
            pose.accent,
            pose.accent_t,
            pose.x,
            pose.y,
            color,
            scale,
            origin,
        );
    }

    img
}

/// Renders a live Fabushi Candy Vinyl frame using a pre-baked `PrismNormalSprite`.
pub fn composite_candy_live_with_sprite(
    sprite: &PrismNormalSprite,
    input: &PrismMotionInput,
    color: CandyColorId,
    finish: CandyFinish,
    pixel_size: u32,
) -> RgbaImage {
    let pose = sample_prism_pose(input);
    composite_candy_rgba(sprite, &pose, color, finish, pixel_size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::avatar::prism_candy::{CANDY_COLOR_COUNT, render_candy_swatch_rgba};
    use crate::avatar::prism_catalog::{PrismColorId, PrismShapeId};
    use crate::avatar::prism_sdf::bake_prism_normal_sprite;
    use crate::contracts::avatar::AvatarMood;

    #[test]
    fn candy_vinyl_renderer_produces_glossy_body_obsidian_bead_eyes_and_distinct_swatches() {
        assert_eq!(CandyColorId::ALL.len(), CANDY_COLOR_COUNT);
        let sprite = bake_prism_normal_sprite(PrismShapeId::Bell, 72);
        let input = PrismMotionInput::calm(PrismShapeId::Bell, PrismColorId::PrismRainbow, 0.0);
        let img = composite_candy_live_with_sprite(
            &sprite,
            &input,
            CandyColorId::ButterLemon,
            CandyFinish::Vinyl,
            72,
        );
        assert_eq!(img.dimensions(), (72, 72));
        assert_eq!(img.get_pixel(0, 0).0[3], 0);
        assert_eq!(img.get_pixel(71, 71).0[3], 0);

        // 3D obsidian bead eyes must be opaque dark-navy beads (NOT carved transparent)
        let span = 100.0 * (1.0 + 2.0 * PRISM_SAFE_MARGIN);
        let scale = 72.0 / span;
        let origin = PRISM_SAFE_MARGIN * 100.0 * scale;
        for eye in &sprite.eyes {
            let ex = (origin + eye.cx * scale).round() as u32;
            let ey = (origin + eye.cy * scale).round() as u32;
            let px = img.get_pixel(ex, ey).0;
            assert!(px[3] > 230, "obsidian bead eye center ({ex},{ey}) must be opaque");
            assert!(
                u16::from(px[0]) + u16::from(px[1]) + u16::from(px[2]) < 260,
                "obsidian bead eye center ({ex},{ey}) must be dark midnight-navy, got {px:?}"
            );
        }

        let mut signatures = std::collections::HashSet::new();
        for col in CandyColorId::ALL {
            let out = composite_candy_live_with_sprite(
                &sprite,
                &input,
                col,
                CandyFinish::Vinyl,
                48,
            );
            let (mut sr, mut sg, mut sb, mut opaque) = (0u64, 0u64, 0u64, 0usize);
            for p in out.pixels() {
                if p.0[3] > 200 {
                    sr += u64::from(p.0[0]);
                    sg += u64::from(p.0[1]);
                    sb += u64::from(p.0[2]);
                    opaque += 1;
                }
            }
            assert!(opaque > 250, "{col:?} rendered too few opaque pixels: {opaque}");
            signatures.insert((sr / opaque as u64, sg / opaque as u64, sb / opaque as u64));

            let swatch = render_candy_swatch_rgba(col, 24);
            assert_eq!(swatch.get_pixel(0, 0).0[3], 0);
            assert!(swatch.get_pixel(12, 12).0[3] > 240);
        }
        assert!(
            signatures.len() >= 15,
            "expected distinct creamy candy colorways, got {}",
            signatures.len()
        );
    }

    #[test]
    fn candy_vinyl_moods_and_soap_bubbles_render_without_panics() {
        let sprite = bake_prism_normal_sprite(PrismShapeId::Lantern, 64);
        for mood in [
            AvatarMood::Idle,
            AvatarMood::Connecting,
            AvatarMood::Working,
            AvatarMood::Waiting,
            AvatarMood::Responded,
            AvatarMood::Failed,
            AvatarMood::Asleep,
        ] {
            let mut inp =
                PrismMotionInput::calm(PrismShapeId::Lantern, PrismColorId::PrismRainbow, 1.1)
                    .with_mood(mood);
            inp.power_t = Some(0.35);
            inp.poke_stage = 2;
            let img = composite_candy_live_with_sprite(
                &sprite,
                &inp,
                CandyColorId::WisteriaLavender,
                CandyFinish::Pearl,
                64,
            );
            assert_eq!(img.dimensions(), (64, 64));
        }
    }
}
