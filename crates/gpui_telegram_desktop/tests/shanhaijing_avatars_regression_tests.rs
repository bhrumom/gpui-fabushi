//! Regression & visual verification suite for Fabushi's 10 Imperial《山海经》2.5D Living Avatars.

use std::collections::HashSet;
use std::path::PathBuf;

use fabushi_ui_specs::avatar::shanhaijing::{
    SHANHAIJING_BEAST_COUNT, SHANHAIJING_CLOUD_ASSET, ShanhaijingBeastId, ShanhaijingMotionInput,
    sample_shanhaijing_pose,
};
use fabushi_ui_specs::contracts::avatar::{BloubExpression, EngineShapeId, PlushState};
use gpui_telegram_desktop::components::avatar::OPENBOT_PLUSH_AVATAR_PRESETS;
use gpui_telegram_desktop::components::bloub_avatar::plush_felt::{
    PlushCharacterId, PlushFeltRenderer, composite_plush_rgba,
};
use gpui_telegram_desktop::components::bloub_avatar::shanhaijing_renderer::{
    ShanhaijingAssets, composite_shanhaijing_live, composite_shanhaijing_pose,
    shanhaijing_assets_available,
};

#[test]
fn all_ten_shanhaijing_beasts_load_composite_at_36_64_128_and_animate_cleanly() {
    let assets = ShanhaijingAssets::global();
    assert!(
        shanhaijing_assets_available() && assets.is_available(),
        "bundled shanhaijing_avatars assets must be discoverable at {:?}",
        assets.root_dir()
    );
    let clouds = assets
        .load_layer(SHANHAIJING_CLOUD_ASSET)
        .expect("decode shared clouds.webp");
    assert!(clouds.width >= 200 && clouds.height >= 200);

    for &beast in &ShanhaijingBeastId::ALL {
        assert!(
            assets.beast_available(beast),
            "beast {} bg.webp must exist",
            beast.as_str()
        );
        let spec = beast.spec();
        for part in [
            Some(spec.parts.bg),
            Some(spec.parts.thumb),
            spec.parts.body,
            spec.parts.body_emote,
            spec.parts.torso,
            spec.parts.head,
            spec.parts.head_emote,
            spec.parts.claw,
            spec.parts.wing_l,
            spec.parts.wing_r,
            spec.parts.tail,
            spec.parts.leg_l,
            spec.parts.leg_r,
        ]
        .into_iter()
        .flatten()
        {
            let rel = format!("{}/{part}", beast.as_str());
            let layer = assets
                .load_layer(&rel)
                .unwrap_or_else(|| panic!("failed to decode {rel}"));
            assert!(
                layer.width >= 200 && layer.height >= 200,
                "{rel} dimensions unexpectedly small: {}x{}",
                layer.width,
                layer.height
            );
            assert!(
                layer.bbox[2] > layer.bbox[0] && layer.bbox[3] > layer.bbox[1],
                "{rel} has empty non-transparent alpha bbox"
            );
        }

        // Composite at 36px (compact row), 64px (sidebar/header), and 128px (hero/inspector)
        for &size in &[36_u32, 64, 128] {
            let input = ShanhaijingMotionInput::calm(beast, 0.85, size >= 112);
            let pose = sample_shanhaijing_pose(&input);
            let rgba = composite_shanhaijing_pose(&pose, size, 1.0, assets)
                .unwrap_or_else(|| panic!("composite failed for {} @ {size}px", beast.as_str()));
            assert_eq!((rgba.width(), rgba.height()), (size, size));

            // Full-bleed circular mask: all 4 outer corners must be transparent
            for (cx, cy) in [(0, 0), (size - 1, 0), (0, size - 1), (size - 1, size - 1)] {
                assert_eq!(
                    rgba.get_pixel(cx, cy).0[3],
                    0,
                    "corner ({cx},{cy}) of {} @ {size}px must be transparent",
                    beast.as_str()
                );
            }

            // Full-bleed circle fills ~pi/4 (~78.5%) of the bounding square with opaque pixels
            let total = (size as usize) * (size as usize);
            let opaque = rgba.pixels().filter(|p| p.0[3] > 200).count();
            let ratio = opaque as f64 / total as f64;
            assert!(
                ratio >= 0.65 && ratio <= 0.85,
                "{} @ {size}px opaque fill ratio {ratio:.3} outside full-bleed circle band",
                beast.as_str()
            );
        }

        // Animate across t = 0.0..=5.0s across calm, hover/emote, thinking, asleep, notify states
        let calm0 = composite_shanhaijing_live(
            &ShanhaijingMotionInput::calm(beast, 0.0, true),
            64,
            1.0,
        )
        .expect("calm t=0.0");

        let mut moved_pixels = 0usize;
        for &t in &[0.0_f64, 0.75, 1.65, 2.5, 3.6, 5.0] {
            let mut hover = ShanhaijingMotionInput::calm(beast, t, true);
            hover.emote_k = 0.85;
            hover.pointer_xy = Some((0.55, -0.35));
            let frame = composite_shanhaijing_live(&hover, 64, 1.0)
                .unwrap_or_else(|| panic!("hover frame failed for {} @ t={t}", beast.as_str()));
            if (t - 1.65).abs() < 1e-6 {
                moved_pixels = calm0
                    .pixels()
                    .zip(frame.pixels())
                    .filter(|(a, b)| {
                        a.0[0].abs_diff(b.0[0]) > 4
                            || a.0[1].abs_diff(b.0[1]) > 4
                            || a.0[2].abs_diff(b.0[2]) > 4
                    })
                    .count();
            }

            let mut thinking = ShanhaijingMotionInput::calm(beast, t, false);
            thinking.thinking = true;
            assert!(composite_shanhaijing_live(&thinking, 48, 1.0).is_some());

            let mut asleep = ShanhaijingMotionInput::calm(beast, t, false);
            asleep.asleep = true;
            assert!(composite_shanhaijing_live(&asleep, 48, 1.0).is_some());

            let mut notify = ShanhaijingMotionInput::calm(beast, t, false);
            notify.notify = true;
            assert!(composite_shanhaijing_live(&notify, 48, 1.0).is_some());
        }
        assert!(
            moved_pixels >= 80,
            "{} must exhibit live skeletal/eye/parallax pixel motion (got only {moved_pixels} changed px)",
            beast.as_str()
        );
    }

    // Optional contact-sheet export for visual audit (disabled by default to keep tests temp-free)
    if let Ok(target) = std::env::var("SHANHAIJING_EXPORT_CONTACT_SHEET") {
        let out_path = if target == "1" || target.is_empty() {
            PathBuf::from("/tmp/rust_shanhaijing_verify.png")
        } else {
            PathBuf::from(target)
        };
        export_contact_sheet(&out_path, assets);
    }
}

#[test]
fn shanhaijing_presets_wire_tokens_and_default_plush_routing_align() {
    assert_eq!(OPENBOT_PLUSH_AVATAR_PRESETS.len(), SHANHAIJING_BEAST_COUNT);
    let mut seen_beasts = HashSet::new();
    for (wire_token, label) in OPENBOT_PLUSH_AVATAR_PRESETS {
        assert!(wire_token.starts_with("plush:"), "wire token {wire_token} must keep plush: prefix");
        assert!(!label.is_empty(), "preset {wire_token} label must be non-empty");
        let slug = wire_token.trim_start_matches("plush:");
        let beast = if let Some(ch) = PlushCharacterId::parse(slug) {
            ShanhaijingBeastId::from_plush_character(ch)
        } else {
            let shape = match slug {
                "squircle" => EngineShapeId::Squircle,
                "nuage" => EngineShapeId::Nuage,
                "fantome" => EngineShapeId::Fantome,
                "poulpe" => EngineShapeId::Poulpe,
                other => panic!("unexpected preset slug {other}"),
            };
            ShanhaijingBeastId::from_engine_shape(shape)
        };
        assert!(
            seen_beasts.insert(beast),
            "duplicate beast mapping for {wire_token} -> {beast:?}"
        );
    }
    assert_eq!(seen_beasts.len(), SHANHAIJING_BEAST_COUNT);

    // Default `composite_plush_rgba` routes into full-bleed circular Shanhaijing compositor
    let mut renderer = PlushFeltRenderer::for_character(PlushCharacterId::Nexo, PlushState::Idle);
    let sample = renderer.sample_plush_frame(0.5, true);
    let rgba = composite_plush_rgba(&sample, 96);
    assert_eq!((rgba.width(), rgba.height()), (96, 96));
    assert_eq!(rgba.get_pixel(0, 0).0[3], 0);
    let opaque = rgba.pixels().filter(|p| p.0[3] > 200).count();
    let ratio = opaque as f64 / (96.0 * 96.0);
    assert!(
        ratio >= 0.65 && ratio <= 0.85,
        "default composite_plush_rgba should produce full-bleed circular Shanhaijing frame (ratio={ratio:.3})"
    );

    // Shape-based route (`EngineShapeId::Squircle` -> Baihu) also composites cleanly
    let mut tiger = PlushFeltRenderer::new(
        EngineShapeId::Squircle,
        "#1893FF",
        BloubExpression::Neutre,
        PlushState::Thinking,
    );
    let tsample = tiger.sample_plush_frame(1.1, true);
    let trgba = composite_plush_rgba(&tsample, 64);
    assert_eq!(trgba.get_pixel(0, 0).0[3], 0);
    assert!(trgba.pixels().filter(|p| p.0[3] > 200).count() > 2600);
}

fn export_contact_sheet(path: &std::path::Path, assets: &ShanhaijingAssets) {
    // 5 columns x 2 rows of beast cells; each cell shows:
    // top: 128px calm + 128px hover/emote; bottom: 64px calm + 36px notify + 36px asleep
    let cols = 5_u32;
    let rows = 2_u32;
    let cell_w = 292_u32;
    let cell_h = 228_u32;
    let pad = 16_u32;
    let w = pad + cols * (cell_w + pad);
    let h = pad + rows * (cell_h + pad);
    let mut sheet = image::RgbaImage::from_pixel(w, h, image::Rgba([28, 28, 30, 255]));

    for (idx, &beast) in ShanhaijingBeastId::ALL.iter().enumerate() {
        let col = (idx as u32) % cols;
        let row = (idx as u32) / cols;
        let ox = pad + col * (cell_w + pad);
        let oy = pad + row * (cell_h + pad);

        // Subtle dark card backdrop
        for py in oy..(oy + cell_h) {
            for px in ox..(ox + cell_w) {
                sheet.put_pixel(px, py, image::Rgba([38, 38, 42, 255]));
            }
        }

        let calm_128 = composite_shanhaijing_pose(
            &sample_shanhaijing_pose(&ShanhaijingMotionInput::calm(beast, 0.9, true)),
            128,
            1.0,
            assets,
        )
        .expect("128px calm");
        let mut hover_in = ShanhaijingMotionInput::calm(beast, 1.85, true);
        hover_in.emote_k = 0.9;
        hover_in.pointer_xy = Some((0.5, -0.35));
        let emote_128 = composite_shanhaijing_pose(
            &sample_shanhaijing_pose(&hover_in),
            128,
            1.0,
            assets,
        )
        .expect("128px emote");
        let calm_64 = composite_shanhaijing_pose(
            &sample_shanhaijing_pose(&ShanhaijingMotionInput::calm(beast, 0.4, false)),
            64,
            1.0,
            assets,
        )
        .expect("64px calm");
        let mut notify_in = ShanhaijingMotionInput::calm(beast, 0.4, false);
        notify_in.notify = true;
        let notify_36 = composite_shanhaijing_pose(
            &sample_shanhaijing_pose(&notify_in),
            36,
            1.0,
            assets,
        )
        .expect("36px notify");
        let mut asleep_in = ShanhaijingMotionInput::calm(beast, 0.4, false);
        asleep_in.asleep = true;
        let asleep_36 = composite_shanhaijing_pose(
            &sample_shanhaijing_pose(&asleep_in),
            36,
            1.0,
            assets,
        )
        .expect("36px asleep");

        blit_rgba(&mut sheet, &calm_128, ox + 12, oy + 12);
        blit_rgba(&mut sheet, &emote_128, ox + 152, oy + 12);
        blit_rgba(&mut sheet, &calm_64, ox + 16, oy + 152);
        blit_rgba(&mut sheet, &notify_36, ox + 104, oy + 166);
        blit_rgba(&mut sheet, &asleep_36, ox + 156, oy + 166);
    }

    sheet
        .save(path)
        .unwrap_or_else(|e| panic!("failed to write contact sheet {}: {e}", path.display()));
}

fn blit_rgba(dst: &mut image::RgbaImage, src: &image::RgbaImage, ox: u32, oy: u32) {
    for y in 0..src.height() {
        for x in 0..src.width() {
            let s = src.get_pixel(x, y).0;
            if s[3] == 0 {
                continue;
            }
            let d = dst.get_pixel(ox + x, oy + y).0;
            let a = f32::from(s[3]) / 255.0;
            let inv = 1.0 - a;
            let r = (f32::from(s[0]) * a + f32::from(d[0]) * inv).round() as u8;
            let g = (f32::from(s[1]) * a + f32::from(d[1]) * inv).round() as u8;
            let b = (f32::from(s[2]) * a + f32::from(d[2]) * inv).round() as u8;
            dst.put_pixel(ox + x, oy + y, image::Rgba([r, g, b, 255]));
        }
    }
}
