//! End-to-End Regression Verification for Fabushi Prism 3D-SDF Rainbow & Jewel Laser Avatars
//! (16 original sculpted objects × 16 Rainbow & Jewel colorways).

use std::collections::HashSet;
use std::sync::Arc;

use fabushi_ui_specs::avatar::{
    PRISM_COLOR_COUNT, PRISM_JEWEL_COUNT, PRISM_RAINBOW_COUNT, PRISM_SHAPE_COUNT, PrismColorGroup,
    PrismColorId, PrismEyeFace, PrismFinish, PrismMotionInput, PrismShapeId,
    is_valid_prism_wire_token, render_prism_swatch_rgba, sample_prism_pose,
};
use fabushi_ui_specs::contracts::avatar::{AgentStepActivity, AvatarMood};
use fabushi_desktop::components::avatar::{
    FABUSHI_PRISM_AVATAR_PRESETS, parse_fabushi_avatar_spec, prism_preset_label,
};
use fabushi_desktop::components::bloub_avatar::{
    AgentAvatarProps, HEAD_CASE_POWER_DURATION_SEC, LiveAvatarSpec, cached_live_prism_render_image,
    cached_prism_swatch_render_image, cached_static_prism_render_image, composite_prism_live,
    is_live_avatar_animating, step_live_avatar_for_test, trigger_live_avatar_power_at,
};
use fabushi_proto::miniapp_contracts::{
    PRISM_AVATAR_COLOR_IDS, PRISM_AVATAR_SHAPES, is_valid_openbot_avatar_shape,
    normalize_fabushi_avatar_shape, resolve_grok_persona_color,
};
use image::RgbaImage;

fn count_changed_pixels(a: &RgbaImage, b: &RgbaImage, channel_thresh: i16) -> usize {
    assert_eq!(a.dimensions(), b.dimensions());
    a.pixels()
        .zip(b.pixels())
        .filter(|(pa, pb)| {
            (i16::from(pa.0[0]) - i16::from(pb.0[0])).abs()
                + (i16::from(pa.0[1]) - i16::from(pb.0[1])).abs()
                + (i16::from(pa.0[2]) - i16::from(pb.0[2])).abs()
                + (i16::from(pa.0[3]) - i16::from(pb.0[3])).abs()
                >= channel_thresh
        })
        .count()
}

fn assert_clean_sculpted_prism_silhouette(img: &RgbaImage, expected_sz: u32, label: &str) {
    assert_eq!(
        img.dimensions(),
        (expected_sz, expected_sz),
        "{label}: unexpected dimensions"
    );
    let max_i = expected_sz - 1;
    // Sculpted 3D silhouettes float cleanly on a transparent canvas (no square/circle backdrop)
    for (cx, cy) in [(0, 0), (max_i, 0), (0, max_i), (max_i, max_i)] {
        assert_eq!(
            img.get_pixel(cx, cy).0[3],
            0,
            "{label}: corner ({cx},{cy}) must be transparent"
        );
    }
    let total = f64::from(expected_sz) * f64::from(expected_sz);
    let opaque = img.pixels().filter(|p| p.0[3] > 180).count() as f64;
    let ratio = opaque / total;
    assert!(
        (0.14..=0.72).contains(&ratio),
        "{label}: sculpted 3D fill ratio {ratio:.3} out of [0.14, 0.72]"
    );

    // Must contain rich multi-tone iridescence / specular depth
    let mut quantized_colors: HashSet<(u8, u8, u8)> = HashSet::new();
    for p in img.pixels() {
        if p.0[3] > 210 {
            quantized_colors.insert((p.0[0] >> 4, p.0[1] >> 4, p.0[2] >> 4));
        }
    }
    assert!(
        quantized_colors.len() >= 10,
        "{label}: expected rich rainbow/jewel specular tones (>= 10), got {}",
        quantized_colors.len()
    );
}

#[test]
fn all_sixteen_prism_shapes_render_cleanly_at_36_64_128_with_cutout_eyes() {
    assert_eq!(PrismShapeId::ALL.len(), PRISM_SHAPE_COUNT);
    assert_eq!(PrismColorId::ALL.len(), PRISM_COLOR_COUNT);
    assert_eq!(PrismColorId::RAINBOW_ALL.len(), PRISM_RAINBOW_COUNT);
    assert_eq!(PrismColorId::JEWEL_ALL.len(), PRISM_JEWEL_COUNT);

    for &shape in &PrismShapeId::ALL {
        let default_col = shape.default_color();
        for &sz in &[36_u32, 64, 128] {
            let input = PrismMotionInput::calm(shape, default_col, 0.0);
            let img = composite_prism_live(&input, sz);
            assert_clean_sculpted_prism_silhouette(
                &img,
                sz,
                &format!("{}@{sz}px", shape.wire_id()),
            );

            // At 128px, verify transparent cutout eyes punch through the sculpted body
            if sz == 128 {
                let mut interior_cutout_px = 0usize;
                for y in (sz / 4)..(sz * 3 / 4) {
                    for x in (sz / 4)..(sz * 3 / 4) {
                        if img.get_pixel(x, y).0[3] < 24 {
                            // Surrounded closely by opaque body pixels on both horizontal sides
                            let left_body = (1..=14)
                                .any(|d| x >= d && img.get_pixel(x - d, y).0[3] > 200);
                            let right_body = (1..=14)
                                .any(|d| x + d < sz && img.get_pixel(x + d, y).0[3] > 200);
                            let up_body = (1..=18)
                                .any(|d| y >= d && img.get_pixel(x, y - d).0[3] > 200);
                            let down_body = (1..=18)
                                .any(|d| y + d < sz && img.get_pixel(x, y + d).0[3] > 200);
                            if left_body && right_body && up_body && down_body {
                                interior_cutout_px += 1;
                            }
                        }
                    }
                }
                assert!(
                    interior_cutout_px >= 12,
                    "{}: expected transparent cutout eye pixels inside sculpted body, found {interior_cutout_px}",
                    shape.wire_id()
                );
            }
        }
    }
}

#[test]
fn all_sixteen_prism_colorways_and_circular_swatches_are_distinct_and_vivid() {
    let mut rendered: Vec<(PrismColorId, RgbaImage)> = Vec::with_capacity(PRISM_COLOR_COUNT);
    for &col in &PrismColorId::ALL {
        let input = PrismMotionInput::calm(PrismShapeId::Bell, col, 0.0);
        let img = composite_prism_live(&input, 64);
        assert_clean_sculpted_prism_silhouette(&img, 64, &format!("bell+{}", col.as_str()));
        rendered.push((col, img));

        // Verify multi-stop circular swatch orb renders cleanly
        let swatch = render_prism_swatch_rgba(col, 36);
        assert_eq!(swatch.dimensions(), (36, 36));
        assert_eq!(swatch.get_pixel(0, 0).0[3], 0);
        assert_eq!(swatch.get_pixel(35, 35).0[3], 0);
        assert!(swatch.get_pixel(18, 18).0[3] > 240);

        // Verify cached GPUI swatch RenderImage returns stable pointer on repeat call
        let img_a = cached_prism_swatch_render_image(col);
        let img_b = cached_prism_swatch_render_image(col);
        assert!(Arc::ptr_eq(&img_a, &img_b));
    }

    // Verify all 16 colorways produce pairwise distinct renders
    for i in 0..rendered.len() {
        for j in (i + 1)..rendered.len() {
            let diff = count_changed_pixels(&rendered[i].1, &rendered[j].1, 18);
            assert!(
                diff >= 80,
                "colorways {} and {} should be visually distinct (only {diff} px changed)",
                rendered[i].0.as_str(),
                rendered[j].0.as_str()
            );
        }
    }

    // Verify group split: 8 Rainbows + 8 Jewels
    assert_eq!(
        PrismColorId::ALL
            .iter()
            .filter(|c| c.group() == PrismColorGroup::Rainbow)
            .count(),
        PRISM_RAINBOW_COUNT
    );
    assert_eq!(
        PrismColorId::ALL
            .iter()
            .filter(|c| c.group() == PrismColorGroup::Jewel)
            .count(),
        PRISM_JEWEL_COUNT
    );
}

#[test]
fn prism_interactive_gaze_petting_poke_stages_and_all_moods_animate_cleanly() {
    let shape = PrismShapeId::Rocket;
    let color = PrismColorId::PrismRainbow;
    let sz = 64_u32;

    let calm = composite_prism_live(&PrismMotionInput::calm(shape, color, 0.0), sz);

    // 1. Pointer gaze left vs right shifts eyes + Fresnel iridescence phase
    let mut gaze_right_in = PrismMotionInput::calm(shape, color, 0.4);
    gaze_right_in.pointer_xy = Some((0.85, -0.3));
    let gaze_right = composite_prism_live(&gaze_right_in, sz);

    let mut gaze_left_in = PrismMotionInput::calm(shape, color, 0.4);
    gaze_left_in.pointer_xy = Some((-0.85, 0.25));
    let gaze_left = composite_prism_live(&gaze_left_in, sz);

    assert!(
        count_changed_pixels(&gaze_right, &gaze_left, 20) >= 60,
        "left vs right pointer gaze must shift eyes & iridescence"
    );

    // 2. Hover petting switches to Happy eye face and visibly transforms avatar
    let mut pet_in = PrismMotionInput::calm(shape, color, 0.5);
    pet_in.petting = true;
    pet_in.pet_side = 1.0;
    let pet_pose = sample_prism_pose(&pet_in);
    assert_eq!(pet_pose.face, PrismEyeFace::Happy);
    let pet_img = composite_prism_live(&pet_in, sz);
    assert!(count_changed_pixels(&calm, &pet_img, 20) >= 40);

    // 3. Click poke stages 1..=4 produce bounce, spin + confetti, double spin + confetti, and dizzy X eyes
    for stage in 1u8..=4u8 {
        let mut poke_in = PrismMotionInput::calm(shape, color, 0.8);
        poke_in.power_t = Some(0.35);
        poke_in.poke_stage = stage;
        let pose = sample_prism_pose(&poke_in);
        match stage {
            1 => assert!(
                pose.y.abs() > 0.01 || (pose.squash - 1.0).abs() > 0.005,
                "stage 1 bounce must displace or squash avatar"
            ),
            2 | 3 => {
                assert!(
                    pose.spin_rad.abs() > 0.1,
                    "stage {stage} spin must rotate avatar"
                );
                assert!(
                    pose.confetti_t.is_some(),
                    "stage {stage} spin must emit confetti behind avatar"
                );
            }
            4 => assert_eq!(pose.face, PrismEyeFace::Dizzy),
            _ => unreachable!(),
        }
        let poke_img = composite_prism_live(&poke_in, sz);
        assert!(
            count_changed_pixels(&calm, &poke_img, 20) >= 50,
            "poke stage {stage} must visibly animate avatar"
        );
    }

    // 4. All 7 AvatarMood states + Working activities render cleanly without panic
    for mood in [
        AvatarMood::Idle,
        AvatarMood::Connecting,
        AvatarMood::Working,
        AvatarMood::Waiting,
        AvatarMood::Responded,
        AvatarMood::Failed,
        AvatarMood::Asleep,
    ] {
        let mut mood_in = PrismMotionInput::calm(shape, color, 1.3).with_mood(mood);
        if mood == AvatarMood::Working {
            mood_in.activity = Some(AgentStepActivity::Searching);
        }
        let img = composite_prism_live(&mood_in, sz);
        assert_eq!(img.dimensions(), (sz, sz));
        assert_eq!(img.get_pixel(0, 0).0[3], 0);
    }
}

#[test]
fn prism_proto_contracts_presets_live_lifecycle_and_lru_cache_hits() {
    assert_eq!(PRISM_AVATAR_SHAPES.len(), PRISM_SHAPE_COUNT);
    assert_eq!(PRISM_AVATAR_COLOR_IDS.len(), PRISM_COLOR_COUNT);
    assert_eq!(FABUSHI_PRISM_AVATAR_PRESETS.len(), PRISM_SHAPE_COUNT);

    // All 16 wire tokens round-trip through proto validation, normalization, desktop parser & labels
    let mut seen_shapes = HashSet::new();
    for (idx, &(spec, label)) in FABUSHI_PRISM_AVATAR_PRESETS.iter().enumerate() {
        assert!(is_valid_prism_wire_token(spec));
        assert!(is_valid_openbot_avatar_shape(spec));
        assert_eq!(PRISM_AVATAR_SHAPES[idx], spec);
        assert_eq!(normalize_fabushi_avatar_shape(spec, "bot-seed"), spec);
        assert_eq!(
            normalize_fabushi_avatar_shape(&spec.to_ascii_uppercase(), "bot-seed"),
            spec
        );
        assert_eq!(prism_preset_label(spec), Some(label));
        let parsed = parse_fabushi_avatar_spec(spec, "obsidian_rainbow");
        assert!(!parsed.style_flat);
        assert_eq!(parsed.prism_shape, Some(PrismShapeId::ALL[idx]));
        assert_eq!(parsed.prism_color, Some(PrismColorId::ObsidianRainbow));
        seen_shapes.insert(PrismShapeId::ALL[idx]);
    }
    assert_eq!(seen_shapes.len(), PRISM_SHAPE_COUNT);

    // All 16 Prism colorway IDs pass through resolve_grok_persona_color verbatim
    for &cid in &PRISM_AVATAR_COLOR_IDS {
        assert_eq!(resolve_grok_persona_color("prism:bell", Some(cid)), cid);
        assert_eq!(
            resolve_grok_persona_color("prism:bell", Some(&cid.to_ascii_uppercase())),
            cid
        );
    }

    // Static 0-FPS cache returns identical Arc pointer on repeat access
    let s1 = cached_static_prism_render_image(
        PrismShapeId::Bell,
        PrismColorId::PrismRainbow,
        PrismFinish::SilkyHolo,
        AvatarMood::Idle,
        64,
    );
    let s2 = cached_static_prism_render_image(
        PrismShapeId::Bell,
        PrismColorId::PrismRainbow,
        PrismFinish::SilkyHolo,
        AvatarMood::Idle,
        64,
    );
    assert!(Arc::ptr_eq(&s1, &s2));

    // Quantized live LRU cache achieves >95% hits across sub-bucket timestamps
    let mut hits = 0usize;
    let total_samples = 120usize;
    let base_in = PrismMotionInput::calm(PrismShapeId::Crown, PrismColorId::HyperCobalt, 1.01)
        .with_mood(AvatarMood::Working);
    let (first_img, _) = cached_live_prism_render_image(&base_in, 64);
    for i in 0..total_samples {
        let mut probe_in = base_in;
        // Stay within the same 12 Hz quantized time bucket (1/12 ~= 0.0833s)
        probe_in.time_sec = 1.005 + (i as f64) * 0.0005;
        let (img, _) = cached_live_prism_render_image(&probe_in, 64);
        if Arc::ptr_eq(&first_img, &img) {
            hits += 1;
        }
    }
    assert!(
        hits * 100 >= total_samples * 95,
        "expected >=95% quantized live LRU hits, got {hits}/{total_samples}"
    );

    // LiveAvatarSpec::with_prism starts at 0 FPS when idle, wakes on click power, settles to 0 FPS
    let key = "regression-prism-bell-click-power";
    let props = AgentAvatarProps::new("prism:bell")
        .with_size(72.0)
        .with_mood(AvatarMood::Idle)
        .with_follow_pointer(true)
        .with_prism_override(Some((PrismShapeId::Bell, PrismColorId::PrismRainbow)));
    let spec = LiveAvatarSpec::new(key, props)
        .with_prism(Some((PrismShapeId::Bell, PrismColorId::PrismRainbow)));

    let r0 = step_live_avatar_for_test(&spec, Some(false), 20.0, 20_000);
    assert!(!r0.is_animating);
    assert!(!is_live_avatar_animating(key));

    let _ = trigger_live_avatar_power_at(key, 22.0);
    let r_mid = step_live_avatar_for_test(&spec, Some(false), 23.0, 23_000);
    assert!(r_mid.is_animating);
    assert!(is_live_avatar_animating(key));

    let r_end = step_live_avatar_for_test(
        &spec,
        Some(false),
        22.0 + HEAD_CASE_POWER_DURATION_SEC + 0.4,
        25_400,
    );
    assert!(!r_end.is_animating);
    assert!(!is_live_avatar_animating(key));
}

#[test]
fn candy_vinyl_all_16_shapes_16_colorways_obsidian_eyes_swatches_and_live_lru() {
    use fabushi_ui_specs::avatar::{
        CANDY_COLOR_COUNT, CANDY_JUICY_COUNT, CANDY_MACARON_COUNT, CandyColorGroup, CandyColorId,
        CandyFinish, is_valid_candy_wire_token, render_candy_swatch_rgba,
    };
    use fabushi_desktop::components::avatar::{
        FABUSHI_CANDY_AVATAR_PRESETS, ResolvedFabushiAvatarStyle, candy_preset_label,
        resolve_live_fabushi_avatar_style,
    };
    use fabushi_desktop::components::bloub_avatar::{
        cached_candy_swatch_render_image, cached_live_candy_render_image,
        cached_static_candy_render_image, composite_candy_live,
    };
    use fabushi_proto::miniapp_contracts::{CANDY_AVATAR_COLOR_IDS, CANDY_AVATAR_SHAPES};

    assert_eq!(CandyColorId::ALL.len(), CANDY_COLOR_COUNT);
    assert_eq!(CandyColorId::MACARON_ALL.len(), CANDY_MACARON_COUNT);
    assert_eq!(CandyColorId::JUICY_ALL.len(), CANDY_JUICY_COUNT);
    assert_eq!(CANDY_AVATAR_SHAPES.len(), PRISM_SHAPE_COUNT);
    assert_eq!(CANDY_AVATAR_COLOR_IDS.len(), CANDY_COLOR_COUNT);
    assert_eq!(FABUSHI_CANDY_AVATAR_PRESETS.len(), PRISM_SHAPE_COUNT);

    // 1. All 16 sculpted objects render cleanly in Candy Vinyl at 36px, 64px, and 128px with
    //    opaque dark midnight-navy 3D obsidian bead eyes (NOT transparent holes).
    for (idx, &shape) in PrismShapeId::ALL.iter().enumerate() {
        let (spec, label) = FABUSHI_CANDY_AVATAR_PRESETS[idx];
        assert_eq!(spec, shape.candy_wire_id());
        assert_eq!(CANDY_AVATAR_SHAPES[idx], spec);
        assert!(is_valid_candy_wire_token(spec));
        assert!(is_valid_openbot_avatar_shape(spec));
        assert_eq!(normalize_fabushi_avatar_shape(spec, "bot-seed"), spec);
        assert_eq!(candy_preset_label(spec), Some(label));

        let default_cc = CandyColorId::default_for_shape(shape);
        for &sz in &[36_u32, 64, 128] {
            let inp = PrismMotionInput::calm(shape, PrismColorId::PrismRainbow, 0.0);
            let img = composite_candy_live(&inp, default_cc, CandyFinish::Vinyl, sz);
            assert_clean_sculpted_prism_silhouette(&img, sz, &format!("{spec}@{sz}px"));

            // At 128px, verify dark glossy midnight-indigo obsidian bead eye pixels exist inside the body
            if sz == 128 {
                let dark_eye_px = img
                    .pixels()
                    .filter(|p| {
                        p.0[3] > 235
                            && u16::from(p.0[0]) + u16::from(p.0[1]) + u16::from(p.0[2]) < 165
                    })
                    .count();
                assert!(
                    dark_eye_px >= 20,
                    "{spec}: expected opaque dark 3D obsidian bead eye pixels, found {dark_eye_px}"
                );
            }
        }
    }

    // 2. All 16 Candy Vinyl colorways (8 Creamy Macarons + 8 Juicy Candies) are visually distinct,
    //    pass proto color normalization verbatim, and produce cached glossy balloon orb swatches.
    let mut rendered: Vec<(CandyColorId, RgbaImage)> = Vec::with_capacity(CANDY_COLOR_COUNT);
    for (idx, &col) in CandyColorId::ALL.iter().enumerate() {
        assert_eq!(CANDY_AVATAR_COLOR_IDS[idx], col.as_str());
        assert_eq!(
            resolve_grok_persona_color("candy:bell", Some(col.as_str())),
            col.as_str()
        );
        let inp = PrismMotionInput::calm(PrismShapeId::Bell, PrismColorId::PrismRainbow, 0.0);
        let img = composite_candy_live(&inp, col, CandyFinish::Vinyl, 64);
        assert_clean_sculpted_prism_silhouette(&img, 64, &format!("candy-bell+{}", col.as_str()));
        rendered.push((col, img));

        let swatch = render_candy_swatch_rgba(col, 36);
        assert_eq!(swatch.dimensions(), (36, 36));
        assert_eq!(swatch.get_pixel(0, 0).0[3], 0);
        assert!(swatch.get_pixel(18, 18).0[3] > 240);

        let a = cached_candy_swatch_render_image(col);
        let b = cached_candy_swatch_render_image(col);
        assert!(Arc::ptr_eq(&a, &b));
    }
    for i in 0..rendered.len() {
        for j in (i + 1)..rendered.len() {
            let diff = count_changed_pixels(&rendered[i].1, &rendered[j].1, 14);
            assert!(
                diff >= 60,
                "candy colorways {} and {} should be visually distinct (only {diff} px changed)",
                rendered[i].0.as_str(),
                rendered[j].0.as_str()
            );
        }
    }
    assert_eq!(
        CandyColorId::ALL
            .iter()
            .filter(|c| c.group() == CandyColorGroup::Macaron)
            .count(),
        CANDY_MACARON_COUNT
    );
    assert_eq!(
        CandyColorId::ALL
            .iter()
            .filter(|c| c.group() == CandyColorGroup::Juicy)
            .count(),
        CANDY_JUICY_COUNT
    );

    // 3. Static 0-FPS cache + quantized live LRU (>95% hits) + LiveAvatarSpec::with_candy lifecycle
    let s1 = cached_static_candy_render_image(
        PrismShapeId::Bell,
        CandyColorId::ButterLemon,
        CandyFinish::Vinyl,
        AvatarMood::Idle,
        64,
    );
    let s2 = cached_static_candy_render_image(
        PrismShapeId::Bell,
        CandyColorId::ButterLemon,
        CandyFinish::Vinyl,
        AvatarMood::Idle,
        64,
    );
    assert!(Arc::ptr_eq(&s1, &s2));

    let mut hits = 0usize;
    let total_samples = 120usize;
    let base_in = PrismMotionInput::calm(PrismShapeId::Teacup, PrismColorId::PrismRainbow, 1.01)
        .with_mood(AvatarMood::Working);
    let (first_img, _) =
        cached_live_candy_render_image(&base_in, CandyColorId::WisteriaLavender, CandyFinish::Vinyl, 64);
    for i in 0..total_samples {
        let mut probe = base_in;
        probe.time_sec = 1.005 + (i as f64) * 0.0005;
        let (img, _) =
            cached_live_candy_render_image(&probe, CandyColorId::WisteriaLavender, CandyFinish::Vinyl, 64);
        if Arc::ptr_eq(&first_img, &img) {
            hits += 1;
        }
    }
    assert!(
        hits * 100 >= total_samples * 95,
        "expected >=95% quantized Candy live LRU hits, got {hits}/{total_samples}"
    );

    let key = "regression-candy-bell-click-power";
    let props = AgentAvatarProps::new("candy:bell")
        .with_size(72.0)
        .with_mood(AvatarMood::Idle)
        .with_follow_pointer(true)
        .with_candy_override(Some((PrismShapeId::Bell, CandyColorId::ButterLemon)));
    let spec = LiveAvatarSpec::new(key, props)
        .with_candy(Some((PrismShapeId::Bell, CandyColorId::ButterLemon)));
    assert!(!step_live_avatar_for_test(&spec, Some(false), 30.0, 30_000).is_animating);
    let _ = trigger_live_avatar_power_at(key, 32.0);
    assert!(step_live_avatar_for_test(&spec, Some(false), 33.0, 33_000).is_animating);
    assert!(
        !step_live_avatar_for_test(
            &spec,
            Some(false),
            32.0 + HEAD_CASE_POWER_DURATION_SEC + 0.4,
            35_400
        )
        .is_animating
    );

    // 4. Legacy bots seamlessly auto-upgrade: bloub:* -> Candy Vinyl; sutra:*/headcase:* -> Prism 3D
    assert!(matches!(
        resolve_live_fabushi_avatar_style("bloub:squircle", "#ff6b6b", "legacy-flat"),
        ResolvedFabushiAvatarStyle::Candy(_, _)
    ));
    assert!(matches!(
        resolve_live_fabushi_avatar_style("sutra:shakya", "", "legacy-sutra"),
        ResolvedFabushiAvatarStyle::Prism(_, _)
    ));
    assert!(matches!(
        resolve_live_fabushi_avatar_style("headcase:astro", "", "legacy-crew"),
        ResolvedFabushiAvatarStyle::Prism(_, _)
    ));
}

#[test]
fn legacy_avatar_elimination_locks_all_surfaces_to_prism_and_candy_3d() {
    use fabushi_ui_specs::avatar::head_cases::HeadCaseId;
    use fabushi_ui_specs::avatar::{CandyColorId, PrismColorId, PrismShapeId};
    use fabushi_ui_specs::contracts::avatar::{AvatarHue, BloubShape};
    use fabushi_desktop::components::avatar::{
        ResolvedFabushiAvatarStyle, render_canonical_bot_avatar,
        render_head_case_bot_avatar_interactive, render_plush_bot_avatar,
        resolve_plush_args_to_3d_style,
    };
    use fabushi_desktop::components::bloub_avatar::plush_felt::render_plush_seed_avatar;
    use fabushi_desktop::components::bloub_avatar::{
        AvatarMotionMode, PlushCharacterId, render_agent_avatar,
    };
    use fabushi_desktop::components::bots::bot_dock_overlay::{
        rasterize_fallback_plush_bgra, rasterize_group_plush_row_bgra,
    };

    // 1. Legacy plush args (seed-only, BloubShape, PlushCharacterId, AvatarHue, Candy colorway)
    //    always resolve cleanly onto Prism 3D or Candy Vinyl 3D.
    assert_eq!(
        resolve_plush_args_to_3d_style(
            "account-user",
            None,
            None,
            None,
            None
        ),
        ResolvedFabushiAvatarStyle::Prism(
            PrismShapeId::from_seed("account-user"),
            PrismColorId::resolve(None, PrismShapeId::from_seed("account-user"), "account-user")
        )
    );
    assert_eq!(
        resolve_plush_args_to_3d_style(
            "bot-paper",
            Some(BloubShape::Triangle),
            None,
            Some(AvatarHue::Violet),
            None
        ),
        ResolvedFabushiAvatarStyle::Prism(PrismShapeId::Paperplane, PrismColorId::UltraViolet)
    );
    assert_eq!(
        resolve_plush_args_to_3d_style(
            "bot-candy",
            Some(BloubShape::Cercle),
            None,
            None,
            Some("wisteria_lavender")
        ),
        ResolvedFabushiAvatarStyle::Candy(PrismShapeId::Bell, CandyColorId::WisteriaLavender)
    );
    assert!(matches!(
        resolve_plush_args_to_3d_style("bot-ch", None, Some(PlushCharacterId::Nexo), None, None),
        ResolvedFabushiAvatarStyle::Prism(_, _)
    ));

    // 2. All legacy entrypoints execute cleanly and route to 3D without panicking.
    let _ = render_plush_bot_avatar("account-rail", None, None, None, 28.0, AvatarMood::Idle, None);
    let _ = render_plush_seed_avatar("fabushi_bot", None, None, AvatarMood::Idle, 0.0, true, 40.0);
    let _ = render_head_case_bot_avatar_interactive(
        "legacy-hc-compat",
        None,
        "sutra:shakya",
        HeadCaseId::Shakya,
        40.0,
        AvatarMood::Idle,
        None,
        false,
        AvatarMotionMode::Idle,
        false,
        None,
        true,
    );
    let _ = render_canonical_bot_avatar(
        "fabushi_bot",
        Some("prism:paperplane"),
        Some("shock_magenta"),
        40.0,
        AvatarMood::Idle,
        None,
        true,
    );
    let mut fallback_props = AgentAvatarProps::new("workflow-agent").with_size(24.0);
    fallback_props.reduced_motion = true;
    let _ = render_agent_avatar(&fallback_props, None, 0.0);

    // 3. Native macOS WKWebView dock overlay fallback & group row rasterizers now produce
    //    sculpted 3D Prism/Candy sprites (transparent corners & sculpted fill ratio <= 0.72),
    //    never full-bleed circular 2.5D Head Cases medallions (~0.785 fill).
    let (fb_bgra, fw, fh, _) =
        rasterize_fallback_plush_bgra("fabushi_bot", None, Some("prism_rainbow"), AvatarMood::Idle, 64);
    assert_eq!((fw, fh), (64, 64));
    assert_eq!(fb_bgra[3], 0, "top-left corner must remain transparent");
    let fb_opaque = fb_bgra.chunks_exact(4).filter(|p| p[3] > 180).count() as f64;
    let fb_ratio = fb_opaque / f64::from(fw * fh);
    assert!(
        (0.14..=0.72).contains(&fb_ratio),
        "dock fallback must render sculpted 3D silhouette (ratio {fb_ratio:.3} outside [0.14, 0.72])"
    );

    let (grp_bgra, gw, gh, _) = rasterize_group_plush_row_bgra(
        &[
            ("bot_a".to_string(), None, Some("butter_lemon".to_string())),
            ("bot_b".to_string(), None, Some("prism_rainbow".to_string())),
        ],
        AvatarMood::Idle,
        48,
    );
    assert!(gw > gh);
    assert_eq!(grp_bgra[3], 0, "group row corner must remain transparent");
    assert!(grp_bgra.chunks_exact(4).any(|p| p[3] > 200));

    // 4. Architecture guard: key UI surfaces and core renderers never reference legacy
    //    Head Cases / Shanhaijing live rendering paths.
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let read_src = |rel: &str| {
        std::fs::read_to_string(manifest.join(rel))
            .unwrap_or_else(|e| panic!("failed to read {rel}: {e}"))
    };

    let codex_plugins = read_src("../fabushi_desktop_content_hub/src/codex_plugins_view.rs");
    assert!(
        !codex_plugins.contains("render_plush_seed_avatar"),
        "Plugins Hub must use render_canonical_bot_avatar instead of legacy render_plush_seed_avatar"
    );
    assert!(
        codex_plugins.contains("render_canonical_bot_avatar")
            && codex_plugins.contains(".fabushi_agent_id")
            && codex_plugins.contains("bot.avatar_shape"),
        "Plugins Hub -> Assistants must render canonical 3D avatars matching Chat Sidebar"
    );

    let marketplace = read_src("../fabushi_desktop_content_hub/src/marketplace_view.rs");
    assert!(
        !marketplace.contains("render_plush_seed_avatar"),
        "Marketplace detail/group views must not call legacy render_plush_seed_avatar"
    );

    let apple_sidebar = read_src("src/views/apple_sidebar.rs");
    assert!(
        !apple_sidebar.contains("render_plush_bot_avatar"),
        "AppleAppSidebar account button must not call legacy render_plush_bot_avatar"
    );
    assert!(
        apple_sidebar.contains("render_canonical_bot_avatar")
            && apple_sidebar.contains("account_avatar_path"),
        "AppleAppSidebar must support custom photo or canonical Prism 3D account avatar"
    );

    let settings_plugins = read_src("src/views/settings/sections/settings_plugins.rs");
    assert!(
        settings_plugins.contains("render_canonical_bot_avatar")
            && settings_plugins.contains("item.avatar_shape"),
        "Settings -> Plugins -> Assistants must render canonical 3D avatars"
    );

    let dock_overlay = read_src("../fabushi_desktop_bots/src/bot_dock_overlay.rs");
    assert!(
        !dock_overlay.contains("composite_plush_rgba"),
        "bot_dock_overlay must composite Prism/Candy 3D sprites instead of legacy composite_plush_rgba"
    );

    let crew_pile = read_src("../fabushi_desktop_ui/src/components/bloub_avatar/crew_pile.rs");
    assert!(
        !crew_pile.contains("shanhaijing_avatars") && !crew_pile.contains("openbot_plush/bloub"),
        "crew_pile must render Prism 3D avatars instead of legacy Shanhaijing/plush bitmaps"
    );

    let clusters_editor = read_src("../fabushi_desktop_ui/src/components/bloub_avatar/clusters_and_editor.rs");
    assert!(
        !clusters_editor.contains("cached_static_head_case_render_image")
            && !clusters_editor.contains("composite_head_case_live"),
        "render_agent_avatar must not fall back to legacy Head Cases"
    );
}

#[test]
fn canonical_user_and_bot_avatar_identity_parity_across_all_surfaces() {
    use fabushi_desktop::components::avatar::{
        ResolvedFabushiAvatarStyle, canonical_bot_avatar_brief, canonical_user_avatar_brief,
        canonical_user_avatar_seed, canonical_user_avatar_style,
        resolve_channel_brief_avatar_style, resolve_live_fabushi_avatar_style,
    };

    // 1. Canonical user avatar seed is strictly immutable by user_id regardless of display name
    //    or @username formatting drift across surfaces (bottom-left rail vs group vs settings).
    let uid = 121u64;
    let seed_rail = canonical_user_avatar_seed(uid, "121", None);
    let seed_group = canonical_user_avatar_seed(uid, "Display Name Changed", Some("@user121"));
    assert_eq!(seed_rail, "user:121");
    assert_eq!(seed_rail, seed_group);

    let direct_style = canonical_user_avatar_style(uid, "121", None);
    let rail_style = resolve_live_fabushi_avatar_style("", "", &seed_rail);
    assert_eq!(
        direct_style, rail_style,
        "bottom-left account rail and canonical_user_avatar_style must produce identical 3D Prism avatar"
    );

    // 2. Group member ChannelAgentBrief for a human user must resolve to the EXACT same Prism
    //    shape & colorway as the bottom-left account button (no plain-seed mangling, no hue override).
    let user_brief = canonical_user_avatar_brief(uid, "121", Some("user121"), None);
    assert_eq!(user_brief.avatar_color, None);
    assert_eq!(user_brief.avatar_hue, None);
    let (resolved_seed, resolved_prism, resolved_candy) =
        resolve_channel_brief_avatar_style(Some(&user_brief), &user_brief.id);
    assert_eq!(resolved_seed, "user:121");
    assert!(resolved_candy.is_none());
    match direct_style {
        ResolvedFabushiAvatarStyle::Prism(shape, color) => {
            assert_eq!(
                resolved_prism,
                Some((shape, color)),
                "group avatar for user:{uid} must match bottom-left account avatar 1:1"
            );
        }
        ResolvedFabushiAvatarStyle::Candy(shape, color) => {
            assert_eq!(resolved_candy, Some((shape, color)));
        }
    }

    // 3. Bot briefs must preserve full `prism:*` / `candy:*` wire shapes and named colorways
    //    (e.g. `prism:camera` + `prism_rainbow`, `candy:lantern` + `peach_cream`) without lossy
    //    stripping through legacy plush normalizers.
    let prism_bot = canonical_bot_avatar_brief(201, "bot-11", "prism:camera", "prism_rainbow", None);
    let (_, bot_prism, bot_candy) =
        resolve_channel_brief_avatar_style(Some(&prism_bot), &prism_bot.id);
    assert_eq!(
        bot_prism,
        Some((
            fabushi_ui_specs::avatar::PrismShapeId::Camera,
            fabushi_ui_specs::avatar::PrismColorId::PrismRainbow
        ))
    );
    assert!(bot_candy.is_none());

    let candy_bot =
        canonical_bot_avatar_brief(202, "bot-github", "candy:rocket", "butter_lemon", None);
    let (_, c_prism, c_candy) =
        resolve_channel_brief_avatar_style(Some(&candy_bot), &candy_bot.id);
    assert!(c_prism.is_none());
    assert_eq!(
        c_candy,
        Some((
            fabushi_ui_specs::avatar::PrismShapeId::Rocket,
            fabushi_ui_specs::avatar::CandyColorId::ButterLemon
        ))
    );
}

#[test]
fn group_owner_resolution_and_topbar_avatar_click_interaction_invariants() {
    use fabushi_desktop::views::context_inspector::ContextInspector;
    use fabushi_desktop::views::drawer::inspector_tabs::MemberItem;

    // 1. ContextInspector::resolved_group_owner accurately identifies the 群主 both via
    //    explicit `owner` role and via `channel_owner_user_id` even when bots are present.
    let mut insp = ContextInspector::new();
    insp.viewer_user_id = Some(121);
    insp.sync_members(
        vec![
            MemberItem {
                id: 501,
                name: "11".to_string(),
                initials: "11".to_string(),
                color: 0,
                role: "AI Bot".to_string(),
                is_online: true,
                is_bot: true,
                ..Default::default()
            },
            MemberItem {
                id: 121,
                name: "121".to_string(),
                initials: "12".to_string(),
                color: 0,
                role: "owner".to_string(),
                is_online: true,
                is_bot: false,
                ..Default::default()
            },
            MemberItem {
                id: 502,
                name: "github".to_string(),
                initials: "GH".to_string(),
                color: 0,
                role: "AI Bot".to_string(),
                is_online: true,
                is_bot: true,
                ..Default::default()
            },
        ],
        String::new(),
        true,
    );
    assert_eq!(insp.channel_owner_user_id, Some(121));
    let owner = insp
        .resolved_group_owner()
        .expect("group owner must resolve");
    assert_eq!(owner.id, 121);
    assert_eq!(owner.name, "121");

    // 2. Source-level architecture invariants guarding against regressions:
    //    - `#topbar-peer-header` MUST `.occlude()` over `WindowControlArea::Drag`
    //    - Group header renders per-member clickable avatars emitting `InspectGroupMember`
    //    - `clusters_and_editor.rs` gates circular cutout discs strictly on `has_custom_photo`
    //    - `apple_sidebar.rs` derives `account_seed` from `canonical_user_avatar_seed`
    //    - `inspector_panels.rs` renders the Group Owner / Focused Member info card
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let read_src = |rel: &str| {
        std::fs::read_to_string(manifest.join(rel))
            .unwrap_or_else(|e| panic!("failed to read {rel}: {e}"))
    };

    let stage_bars = read_src("src/views/stage/stage_bars.rs");
    for fn_anchor in [
        "fn render_openbot_conversation_header",
        "fn render_muse_avatar_and_pill_column",
    ] {
        let fn_idx = stage_bars
            .find(fn_anchor)
            .unwrap_or_else(|| panic!("{fn_anchor} present"));
        let peer_rel = stage_bars[fn_idx..]
            .find(".id(\"topbar-peer-header\")")
            .unwrap_or_else(|| panic!("#topbar-peer-header present in {fn_anchor}"));
        let peer_idx = fn_idx + peer_rel;
        let peer_hdr_snippet =
            &stage_bars[peer_idx..(peer_idx + 220).min(stage_bars.len())];
        assert!(
            peer_hdr_snippet.contains(".occlude()"),
            "#topbar-peer-header in {fn_anchor} must call .occlude() so WindowControlArea::Drag cannot swallow clicks"
        );
    }
    assert!(
        stage_bars.contains("topbar-group-member-avatar")
            && stage_bars.contains("TopBarUiAction::InspectGroupMember"),
        "group stage header must expose clickable per-member avatars emitting InspectGroupMember"
    );

    let clusters = read_src("../fabushi_desktop_ui/src/components/bloub_avatar/clusters_and_editor.rs");
    assert!(
        clusters.contains("let has_custom_photo =")
            && clusters.contains(".when(has_custom_photo, |el|"),
        "group Row/Cluster avatar renderer must only apply circular cutout discs to custom uploaded photos"
    );

    let apple_sidebar = read_src("src/views/apple_sidebar.rs");
    assert!(
        apple_sidebar.contains("canonical_user_avatar_seed(")
            && apple_sidebar.contains("account_user_id"),
        "bottom-left AppleAppSidebar must derive account avatar from canonical_user_avatar_seed(account_user_id)"
    );

    let inspector_panels = read_src("src/views/drawer/inspector_panels.rs");
    assert!(
        inspector_panels.contains("openbot-ch-focused-member-card")
            && inspector_panels.contains("resolved_group_owner()"),
        "group profile / settings panel must surface the Group Owner & Focused Member info card"
    );
}

