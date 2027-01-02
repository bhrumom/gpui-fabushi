//! Pure-code 2.5D editorial ink & Ben-Day halftone avatar renderer (`tiny-skia`)
//! for all 30 Fabushi Head Cases characters (12 Buddhist Sutra figures + 18 Crew &《山海经》).
//!
//! Zero external WebP/PNG dependencies, zero `unsafe`, reusable thread-local scratch pixmaps,
//! and strict Ben-Day halftone clipping across every resolution from 36px to 256px+.

mod canvas;
mod crew_chars;
mod crew_chars_front;
mod crew_fx;
mod face_base;
mod sutra_chars;
mod sutra_fx;

use fabushi_ui_specs::avatar::{
    HeadCaseFramePose, HeadCaseMotionInput, sample_head_case_pose,
};

use super::plush_felt::{PlushFrameSample, desaturate_rgba_image};
use canvas::{DrawCtx, pixmap_to_rgba_image, with_scratch_pixmaps};
use face_base::BustGeom;

/// Composites one 2.5D editorial ink & Ben-Day halftone Head Cases frame from an evaluated pose.
pub fn composite_head_case_pose(
    pose: &HeadCaseFramePose,
    pixel_size: u32,
    saturation: f64,
    round_medallion: bool,
    show_fx_bubbles: bool,
) -> image::RgbaImage {
    let sz = pixel_size.clamp(8, 1024);
    let sz_f = sz as f32;
    let spec = pose.spec();

    // Portrait framing matching fabushi_head_cases_v2.html medallions with headroom for tall crowns.
    let cx = sz_f * 0.50;
    let cy = sz_f * 0.61;
    let r = sz_f * 0.265;
    let g = BustGeom::from_pose(pose, &spec, r);
    let bob_y = (pose.bob_y as f32) * r;
    let jitter_x = (pose.jitter_x as f32) * r;
    let is_sutra = spec.id.is_sutra();

    let rendered = with_scratch_pixmaps(sz, |canvas_pm, bust_pm, spare_masks| {
        // -------------------------------------------------------------------
        // PASS 1: BUST LAYER (LAYERS A..G) INTO SEPARATE PIXMAP FOR SOFT FADE
        // -------------------------------------------------------------------
        {
            let mut ctx = DrawCtx::new(bust_pm, spare_masks);
            ctx.save();
            ctx.translate(cx + jitter_x, cy + bob_y);

            if !is_sutra {
                crew_chars::draw_crew_pre_bust(&mut ctx, &spec, &g);
            }

            ctx.save();
            ctx.mul_alpha(pose.phantom_alpha as f32);

            // LAYER A: Back props (reverse parallax behind neck & head)
            let back_shift = -g.yaw.sin() * r * 0.34;
            ctx.save();
            ctx.translate(back_shift * 0.85, 0.0);
            ctx.rotate(g.roll * 0.40);
            if is_sutra {
                sutra_chars::draw_sutra_back_prop(&mut ctx, &spec, &g);
            } else {
                crew_chars::draw_crew_back_prop(&mut ctx, &spec, &g);
            }
            ctx.restore();

            // LAYER B: Torso bust (strictly clipped Ben-Day halftone), chest ornaments & neck
            let torso_shift = g.yaw.sin() * r * 0.16;
            let chest_x = g.yaw.sin() * r * 0.36;
            ctx.save();
            ctx.translate(torso_shift * 0.48, 0.0);
            let torso_path = face_base::draw_torso_base(&mut ctx, &spec, &g);
            if is_sutra {
                sutra_chars::draw_sutra_chest(&mut ctx, &spec, &g, chest_x, torso_path.as_ref());
            } else {
                crew_chars::draw_crew_chest(&mut ctx, &spec, &g, chest_x);
            }
            face_base::draw_neck(&mut ctx, &spec, &g);
            ctx.restore();

            // LAYER C: Head volume (far ear, hoods/back antlers, base + Ben-Day halftone)
            ctx.save();
            ctx.translate(0.0, g.head_cy);
            ctx.rotate(g.roll);
            ctx.translate(0.0, -g.head_cy);

            let left_ear_back = g.yaw < 0.0;
            let right_ear_back = g.yaw > 0.0;
            if left_ear_back {
                face_base::draw_ear(&mut ctx, &spec, &g, -1.0);
            }
            if right_ear_back {
                face_base::draw_ear(&mut ctx, &spec, &g, 1.0);
            }

            if is_sutra {
                sutra_chars::draw_sutra_back_head_ornament(&mut ctx, &spec, &g);
            } else {
                crew_chars::draw_crew_back_head_ornament(&mut ctx, &spec, &g);
            }

            face_base::draw_head_base_with_halftone(&mut ctx, &spec, &g, |c| {
                if is_sutra {
                    sutra_chars::draw_sutra_head_surface(c, &spec, &g);
                } else {
                    crew_chars::draw_crew_head_surface(c, &spec, &g);
                }
            });

            // LAYER D: Enclosed helmet windows (Astro visor & Diver porthole)
            if !is_sutra {
                crew_chars::draw_crew_helmet_window(&mut ctx, &spec, &g);
            }

            // LAYER E: Editorial eyes & brows, 3/4 profile nose, mouth, urna/beard/eyewear
            face_base::draw_eyes_and_brows(&mut ctx, &spec, pose, &g);
            face_base::draw_profile_nose(&mut ctx, &spec, &g);
            face_base::draw_mouth(&mut ctx, &spec, pose, &g);
            if is_sutra {
                sutra_chars::draw_sutra_facial_hair(&mut ctx, &spec, &g);
            } else {
                crew_chars::draw_crew_facial_hair_and_eyewear(&mut ctx, &spec, &g);
            }

            // LAYER F: Front hair, crowns, ushnisha, helmets & headwear
            if is_sutra {
                sutra_chars::draw_sutra_front_headwear(&mut ctx, &spec, &g);
            } else {
                crew_chars::draw_crew_front_headwear(&mut ctx, &spec, &g);
            }

            // Near-side ear drawn cleanly on top
            if !left_ear_back {
                face_base::draw_ear(&mut ctx, &spec, &g, -1.0);
            }
            if !right_ear_back {
                face_base::draw_ear(&mut ctx, &spec, &g, 1.0);
            }

            ctx.restore(); // end head roll
            ctx.restore(); // end phantom_alpha
            ctx.restore(); // end bust translate

            // LAYER G: Soft feathered vertical bottom fade
            let fade_start = cy + bob_y + r * 0.92;
            let fade_end = cy + bob_y + r * 1.56;
            ctx.apply_soft_bottom_fade(fade_start, fade_end);
        }

        // -------------------------------------------------------------------
        // PASS 2: ARCHIVAL LINEN PAPER + COMPOSITED BUST + UN-FADED LAYER H FX
        // -------------------------------------------------------------------
        {
            let mut ctx = DrawCtx::new(canvas_pm, spare_masks);
            ctx.paint_archival_paper_backdrop();
            ctx.blit_pixmap_identity(bust_pm);

            ctx.save();
            ctx.translate(cx + jitter_x, cy + bob_y);

            if is_sutra {
                sutra_fx::draw_sutra_ambient_fx(&mut ctx, &spec, &g);
            } else {
                crew_fx::draw_crew_ambient_fx(&mut ctx, &spec, &g);
            }

            if g.p_t > 0.0 || g.p_env > 0.001 {
                if is_sutra {
                    sutra_fx::draw_sutra_power_fx(&mut ctx, &spec, &g, show_fx_bubbles);
                } else {
                    crew_fx::draw_crew_power_fx(&mut ctx, &spec, &g, show_fx_bubbles);
                }
            }

            // Agent mood ornaments
            if pose.thinking {
                ctx.draw_thinking_dots(r, g.time);
            } else if pose.asleep {
                ctx.draw_asleep_z(r, g.time, g.lw);
            } else if pose.notify {
                ctx.draw_waiting_badge_dot(r, g.time, g.lw);
            }

            ctx.restore();
        }

        pixmap_to_rgba_image(canvas_pm, round_medallion)
    })
    .unwrap_or_else(|| image::RgbaImage::new(sz, sz));

    let eff_sat = if pose.asleep {
        saturation.min(0.48)
    } else {
        saturation
    };
    if (eff_sat - 1.0).abs() > 1e-4 {
        desaturate_rgba_image(&rendered, eff_sat)
    } else {
        rendered
    }
}

/// Composites a live Head Cases 2.5D frame directly from a [`HeadCaseMotionInput`].
pub fn composite_head_case_live(
    input: &HeadCaseMotionInput,
    pixel_size: u32,
    saturation: f64,
    round_medallion: bool,
) -> image::RgbaImage {
    let pose = sample_head_case_pose(input);
    let show_fx_bubbles = input.is_hero && !round_medallion;
    composite_head_case_pose(&pose, pixel_size, saturation, round_medallion, show_fx_bubbles)
}

/// Composites a legacy [`PlushFrameSample`] through the pure-code 2.5D Head Cases engine.
pub fn try_composite_head_case_from_plush(
    sample: &PlushFrameSample,
    pixel_size: u32,
    saturation: f64,
) -> image::RgbaImage {
    let input = HeadCaseMotionInput::from_plush_sample_sized(sample, pixel_size);
    let pose = sample_head_case_pose(&input);
    composite_head_case_pose(&pose, pixel_size, saturation, true, false)
}

#[cfg(test)]
mod tests {
    use fabushi_ui_specs::avatar::{HeadCaseId, HeadCaseMotionInput};

    use super::*;

    #[test]
    fn scratch_pixmaps_render_deterministic_circle_medallions() {
        let input = HeadCaseMotionInput::calm(HeadCaseId::Shakya, 1.5, false);
        let a = composite_head_case_live(&input, 64, 1.0, true);
        let b = composite_head_case_live(&input, 64, 1.0, true);
        assert_eq!(a.dimensions(), (64, 64));
        assert_eq!(a.as_raw(), b.as_raw());
        // Circular medallion corners must be strictly transparent
        assert_eq!(a.get_pixel(0, 0)[3], 0);
        assert_eq!(a.get_pixel(63, 0)[3], 0);
        assert_eq!(a.get_pixel(0, 63)[3], 0);
        assert_eq!(a.get_pixel(63, 63)[3], 0);
        // Center must be fully opaque
        assert_eq!(a.get_pixel(32, 32)[3], 255);
    }
}
