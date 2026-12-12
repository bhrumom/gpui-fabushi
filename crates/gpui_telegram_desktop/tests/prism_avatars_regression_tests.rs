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
use gpui_telegram_desktop::components::avatar::{
    FABUSHI_PRISM_AVATAR_PRESETS, parse_fabushi_avatar_spec, prism_preset_label,
};
use gpui_telegram_desktop::components::bloub_avatar::{
    AgentAvatarProps, HEAD_CASE_POWER_DURATION_SEC, LiveAvatarSpec, cached_live_prism_render_image,
    cached_prism_swatch_render_image, cached_static_prism_render_image, composite_prism_live,
    is_live_avatar_animating, step_live_avatar_for_test, trigger_live_avatar_power_at,
};
use gpui_telegram_proto::miniapp_contracts::{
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
    use gpui_telegram_desktop::components::avatar::{
        FABUSHI_CANDY_AVATAR_PRESETS, ResolvedFabushiAvatarStyle, candy_preset_label,
        resolve_live_fabushi_avatar_style,
    };
    use gpui_telegram_desktop::components::bloub_avatar::{
        cached_candy_swatch_render_image, cached_live_candy_render_image,
        cached_static_candy_render_image, composite_candy_live,
    };
    use gpui_telegram_proto::miniapp_contracts::{CANDY_AVATAR_COLOR_IDS, CANDY_AVATAR_SHAPES};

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
