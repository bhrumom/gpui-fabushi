//! End-to-End Regression & Visual Contact-Sheet Verification for Fabushi's 30 Pure-Code
//! 2.5D Head Cases Living Avatars (12 Buddhist Sutra + 18 Crew &《山海经》).

use std::collections::HashSet;
use std::path::PathBuf;

use fabushi_ui_specs::avatar::head_cases::{
    HEAD_CASE_COUNT, HEAD_CASE_CREW_COUNT, HEAD_CASE_POWER_DURATION_SEC, HEAD_CASE_SUTRA_COUNT,
    HeadCaseGroup, HeadCaseId, HeadCaseMotionInput, sample_head_case_pose,
};
use fabushi_ui_specs::contracts::avatar::{AvatarMood, PlushState};
use gpui_telegram_desktop::components::avatar::{
    FABUSHI_ALL_HEAD_CASE_PRESETS, FABUSHI_CREW_AVATAR_PRESETS, FABUSHI_SUTRA_AVATAR_PRESETS,
    OPENBOT_PLUSH_AVATAR_PRESETS, head_case_preset_label, parse_fabushi_avatar_spec,
    shanhaijing_preset_label,
};
use gpui_telegram_desktop::components::bloub_avatar::{
    AgentAvatarProps, LiveAvatarSpec, PlushCharacterId, PlushFeltRenderer, composite_head_case_live,
    composite_head_case_pose, composite_plush_rgba, is_live_avatar_animating,
    step_live_avatar_for_test, trigger_live_avatar_power_at,
};
use gpui_telegram_proto::miniapp_contracts::{
    is_valid_openbot_avatar_shape, normalize_fabushi_avatar_shape,
};
use image::{Rgba, RgbaImage};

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

fn assert_clean_circular_medallion(img: &RgbaImage, expected_sz: u32, label: &str) {
    assert_eq!(
        img.dimensions(),
        (expected_sz, expected_sz),
        "{label}: unexpected dimensions"
    );
    let max_i = expected_sz - 1;
    for (cx, cy) in [(0, 0), (max_i, 0), (0, max_i), (max_i, max_i)] {
        assert_eq!(
            img.get_pixel(cx, cy).0[3],
            0,
            "{label}: corner ({cx},{cy}) must be transparent"
        );
    }
    let total = f64::from(expected_sz) * f64::from(expected_sz);
    let opaque = img.pixels().filter(|p| p.0[3] > 200).count() as f64;
    let ratio = opaque / total;
    assert!(
        (0.65..=0.85).contains(&ratio),
        "{label}: circular fill ratio {ratio:.3} out of [0.65, 0.85]"
    );
    // Verify non-blank multi-tone editorial ink/fill content inside the circle
    let mut quantized_colors: HashSet<(u8, u8, u8)> = HashSet::new();
    for p in img.pixels() {
        if p.0[3] > 220 {
            quantized_colors.insert((p.0[0] >> 4, p.0[1] >> 4, p.0[2] >> 4));
        }
    }
    assert!(
        quantized_colors.len() >= 6,
        "{label}: expected rich editorial ink/halftone palette (>= 6 quantized tones), got {}",
        quantized_colors.len()
    );
}

#[test]
fn all_thirty_head_cases_composite_cleanly_at_36_64_128_with_circular_mask() {
    assert_eq!(HeadCaseId::ALL.len(), HEAD_CASE_COUNT);
    assert_eq!(HeadCaseId::SUTRA_ALL.len(), HEAD_CASE_SUTRA_COUNT);
    assert_eq!(HeadCaseId::CREW_ALL.len(), HEAD_CASE_CREW_COUNT);

    for &id in &HeadCaseId::ALL {
        for &sz in &[36_u32, 64, 128] {
            let input = HeadCaseMotionInput::calm(id, 0.0, sz >= 112);
            let img = composite_head_case_live(&input, sz, 1.0, true);
            assert_clean_circular_medallion(
                &img,
                sz,
                &format!("{}@{sz}px", id.wire_id()),
            );
        }
    }
}

#[test]
fn all_thirty_head_cases_exhibit_true_25d_motion_gaze_power_and_moods() {
    let sz = 64_u32;
    let moods = [
        AvatarMood::Connecting,
        AvatarMood::Working,
        AvatarMood::Waiting,
        AvatarMood::Responded,
        AvatarMood::Failed,
        AvatarMood::Asleep,
    ];

    for &id in &HeadCaseId::ALL {
        let calm_in = HeadCaseMotionInput::calm(id, 0.0, false);
        let calm_img = composite_head_case_live(&calm_in, sz, 1.0, true);

        // 1. Right 3/4 gaze turn
        let mut gaze_right_in = HeadCaseMotionInput::calm(id, 1.1, false);
        gaze_right_in.pointer_xy = Some((0.85, -0.28));
        let gaze_right_img = composite_head_case_live(&gaze_right_in, sz, 1.0, true);
        let right_diff = count_changed_pixels(&calm_img, &gaze_right_img, 24);
        assert!(
            right_diff >= 60,
            "{}: right cursor gaze must turn head in 2.5D (changed {right_diff} px)",
            id.wire_id()
        );

        // 2. Left 3/4 gaze turn differs strongly from right turn
        let mut gaze_left_in = HeadCaseMotionInput::calm(id, 1.1, false);
        gaze_left_in.pointer_xy = Some((-0.85, 0.22));
        let gaze_left_img = composite_head_case_live(&gaze_left_in, sz, 1.0, true);
        let lr_diff = count_changed_pixels(&gaze_right_img, &gaze_left_img, 24);
        assert!(
            lr_diff >= 80,
            "{}: left vs right 2.5D head turn must differ markedly (changed {lr_diff} px)",
            id.wire_id()
        );

        // 3. Bespoke click/emote signature power animation
        let mut power_in = HeadCaseMotionInput::calm(id, 1.25, true);
        power_in.power_t = Some(0.45);
        power_in.emote_k = 0.85;
        let power_pose = sample_head_case_pose(&power_in);
        let power_img = composite_head_case_pose(&power_pose, sz, 1.0, true, true);
        let power_diff = count_changed_pixels(&calm_img, &power_img, 24);
        assert!(
            power_diff >= 40,
            "{}: signature power animation must visibly transform avatar (changed {power_diff} px)",
            id.wire_id()
        );

        // 4. All 6 non-idle moods render cleanly inside circular medallion
        for mood in moods {
            let mood_in = HeadCaseMotionInput::calm(id, 1.4, false).with_mood(mood);
            let mood_img = composite_head_case_live(&mood_in, sz, 1.0, true);
            assert_clean_circular_medallion(
                &mood_img,
                sz,
                &format!("{}@{mood:?}", id.wire_id()),
            );
            if matches!(mood, AvatarMood::Asleep | AvatarMood::Waiting) {
                let mood_diff = count_changed_pixels(&calm_img, &mood_img, 24);
                assert!(
                    mood_diff >= 15,
                    "{}: mood {mood:?} must visibly differ from calm (changed {mood_diff} px)",
                    id.wire_id()
                );
            }
        }
    }
}

#[test]
fn head_case_presets_proto_validation_legacy_plush_and_click_power_lifecycle() {
    assert_eq!(FABUSHI_SUTRA_AVATAR_PRESETS.len(), HEAD_CASE_SUTRA_COUNT);
    assert_eq!(FABUSHI_CREW_AVATAR_PRESETS.len(), HEAD_CASE_CREW_COUNT);
    assert_eq!(FABUSHI_ALL_HEAD_CASE_PRESETS.len(), HEAD_CASE_COUNT);
    assert_eq!(OPENBOT_PLUSH_AVATAR_PRESETS.len(), 10);

    // Every sutra:* and headcase:* preset passes proto validation, normalization, parsing, and labels
    let mut seen_ids = HashSet::new();
    for (idx, &(spec, label)) in FABUSHI_ALL_HEAD_CASE_PRESETS.iter().enumerate() {
        assert!(
            is_valid_openbot_avatar_shape(spec),
            "proto must accept {spec}"
        );
        assert_eq!(normalize_fabushi_avatar_shape(spec, "bot-seed"), spec);
        assert_eq!(
            normalize_fabushi_avatar_shape(&spec.to_ascii_uppercase(), "bot-seed"),
            spec
        );
        let parsed = parse_fabushi_avatar_spec(spec, "");
        assert!(!parsed.style_flat);
        let hc = parsed.head_case.expect("parsed head_case");
        assert_eq!(hc.index(), idx);
        assert_eq!(hc.wire_id(), spec);
        if idx < HEAD_CASE_SUTRA_COUNT {
            assert_eq!(hc.group(), HeadCaseGroup::Sutra);
            assert!(spec.starts_with("sutra:"));
        } else {
            assert_eq!(hc.group(), HeadCaseGroup::Crew);
            assert!(spec.starts_with("headcase:"));
        }
        assert_eq!(head_case_preset_label(spec), Some(label));
        seen_ids.insert(hc);
    }
    assert_eq!(seen_ids.len(), HEAD_CASE_COUNT);

    // All 10 legacy plush:* presets preserve wire tokens/labels and route cleanly through composite_plush_rgba
    let mut legacy_ids = HashSet::new();
    for &(spec, label) in &OPENBOT_PLUSH_AVATAR_PRESETS {
        assert!(is_valid_openbot_avatar_shape(spec));
        assert_eq!(shanhaijing_preset_label(spec), Some(label));
        assert!(head_case_preset_label(spec).is_some());
        let parsed = parse_fabushi_avatar_spec(spec, "");
        let hc = parsed.head_case.expect("legacy plush maps to HeadCaseId");
        legacy_ids.insert(hc);
    }
    assert_eq!(legacy_ids.len(), 10);

    // PlushFeltRenderer -> composite_plush_rgba routes directly to pure-code Head Cases circular medallions
    for ch in [
        PlushCharacterId::Nexo,
        PlushCharacterId::Vita,
        PlushCharacterId::Cloe,
        PlushCharacterId::Malu,
        PlushCharacterId::Yoshi,
        PlushCharacterId::Fred,
    ] {
        let mut renderer = PlushFeltRenderer::for_character(ch, PlushState::Idle);
        let sample = renderer.sample_plush_frame(0.5, true);
        let rgba = composite_plush_rgba(&sample, 96);
        assert_clean_circular_medallion(&rgba, 96, &format!("plush:{ch:?}"));
    }

    // LiveAvatarSpec click-to-power lifecycle wakes idle Sutra avatar and settles back to 0 FPS
    let key = "regression-sutra-shakya-click-power";
    let props = AgentAvatarProps::new("sutra:shakya")
        .with_size(72.0)
        .with_mood(AvatarMood::Idle)
        .with_follow_pointer(true)
        .with_head_case_override(Some(HeadCaseId::Shakya));
    let spec = LiveAvatarSpec::new(key, props).with_head_case(Some(HeadCaseId::Shakya));

    let r0 = step_live_avatar_for_test(&spec, Some(false), 10.0, 10_000);
    assert!(!r0.is_animating);
    assert!(!is_live_avatar_animating(key));

    let _ = trigger_live_avatar_power_at(key, 12.0);
    let r_mid = step_live_avatar_for_test(&spec, Some(false), 13.0, 13_000);
    assert!(r_mid.is_animating);
    assert!(is_live_avatar_animating(key));

    let r_end = step_live_avatar_for_test(
        &spec,
        Some(false),
        12.0 + HEAD_CASE_POWER_DURATION_SEC + 0.4,
        15_400,
    );
    assert!(!r_end.is_animating);
    assert!(!is_live_avatar_animating(key));

    // Optional contact-sheet export for visual QA (`HEAD_CASES_EXPORT_CONTACT_SHEET=/path/to/out.png`)
    if let Ok(out_path) = std::env::var("HEAD_CASES_EXPORT_CONTACT_SHEET") {
        let out_path = PathBuf::from(out_path);
        export_all_30_head_cases_contact_sheet(&out_path);
        assert!(
            out_path.is_file(),
            "contact sheet must exist at {}",
            out_path.display()
        );
    }
}

fn blit_rgba_over(dst: &mut RgbaImage, src: &RgbaImage, ox: u32, oy: u32) {
    let (dw, dh) = dst.dimensions();
    for sy in 0..src.height() {
        let dy = oy + sy;
        if dy >= dh {
            continue;
        }
        for sx in 0..src.width() {
            let dx = ox + sx;
            if dx >= dw {
                continue;
            }
            let sp = src.get_pixel(sx, sy).0;
            let sa = f32::from(sp[3]) / 255.0;
            if sa <= 0.001 {
                continue;
            }
            let dp = dst.get_pixel(dx, dy).0;
            let inv = 1.0 - sa;
            let out = [
                (f32::from(sp[0]) * sa + f32::from(dp[0]) * inv).round().clamp(0.0, 255.0) as u8,
                (f32::from(sp[1]) * sa + f32::from(dp[1]) * inv).round().clamp(0.0, 255.0) as u8,
                (f32::from(sp[2]) * sa + f32::from(dp[2]) * inv).round().clamp(0.0, 255.0) as u8,
                255,
            ];
            dst.put_pixel(dx, dy, Rgba(out));
        }
    }
}

fn fill_rect(dst: &mut RgbaImage, x: u32, y: u32, w: u32, h: u32, color: Rgba<u8>) {
    let (dw, dh) = dst.dimensions();
    for py in y..y.saturating_add(h).min(dh) {
        for px in x..x.saturating_add(w).min(dw) {
            dst.put_pixel(px, py, color);
        }
    }
}

fn stroke_rect(dst: &mut RgbaImage, x: u32, y: u32, w: u32, h: u32, color: Rgba<u8>) {
    fill_rect(dst, x, y, w, 1, color);
    fill_rect(dst, x, y + h.saturating_sub(1), w, 1, color);
    fill_rect(dst, x, y, 1, h, color);
    fill_rect(dst, x + w.saturating_sub(1), y, 1, h, color);
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        ':' => [0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
        _ => [0b00000; 7],
    }
}

fn draw_ascii_text(dst: &mut RgbaImage, x: u32, y: u32, text: &str, scale: u32, color: Rgba<u8>) {
    let mut cx = x;
    for ch in text.chars() {
        let rows = glyph_5x7(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            for rx in 0..5_u32 {
                if (bits & (1 << (4 - rx))) != 0 {
                    fill_rect(
                        dst,
                        cx + rx * scale,
                        y + (ry as u32) * scale,
                        scale,
                        scale,
                        color,
                    );
                }
            }
        }
        cx += 6 * scale;
    }
}

fn export_all_30_head_cases_contact_sheet(out_path: &PathBuf) {
    // 6 columns x 5 rows = 30 cells: Rows 0-1 = 12 Sutra; Rows 2-4 = 18 Crew & Shanhaijing.
    // Each cell renders:
    //   Top row: 128px 3/4 resting turn + 128px active signature power FX
    //   Bottom strip: 56px calm medallion + 40px waiting + 40px asleep + English ID label
    let cols = 6_u32;
    let rows = 5_u32;
    let pad = 16_u32;
    let header_h = 44_u32;
    let cell_w = 286_u32;
    let cell_h = 216_u32;
    let gap = 12_u32;
    let sheet_w = pad * 2 + cols * cell_w + (cols - 1) * gap;
    let sheet_h = pad * 2 + header_h + rows * cell_h + (rows - 1) * gap;

    let bg = Rgba([0xD5, 0xD0, 0xC6, 0xFF]);
    let card_bg = Rgba([0xE6, 0xE2, 0xD9, 0xFF]);
    let sutra_border = Rgba([0x9C, 0x5B, 0x2E, 0xFF]);
    let crew_border = Rgba([0x2B, 0x27, 0x23, 0xFF]);
    let ink = Rgba([0x23, 0x1F, 0x1B, 0xFF]);
    let muted = Rgba([0x66, 0x5D, 0x54, 0xFF]);

    let mut sheet = RgbaImage::from_pixel(sheet_w, sheet_h, bg);
    draw_ascii_text(
        &mut sheet,
        pad,
        pad + 8,
        "FABUSHI HEAD CASES 2.5D - ALL 30 RUST TINY-SKIA AVATARS (12 SUTRA + 18 CREW)",
        2,
        ink,
    );

    for (idx, &id) in HeadCaseId::ALL.iter().enumerate() {
        let col = (idx as u32) % cols;
        let row = (idx as u32) / cols;
        let cx = pad + col * (cell_w + gap);
        let cy = pad + header_h + row * (cell_h + gap);

        fill_rect(&mut sheet, cx, cy, cell_w, cell_h, card_bg);
        stroke_rect(
            &mut sheet,
            cx,
            cy,
            cell_w,
            cell_h,
            if id.is_sutra() { sutra_border } else { crew_border },
        );

        let title = format!("{:02} {}", idx + 1, id.display_en());
        draw_ascii_text(&mut sheet, cx + 10, cy + 8, &title, 2, ink);
        draw_ascii_text(
            &mut sheet,
            cx + cell_w - 86,
            cy + 12,
            if id.is_sutra() { "SUTRA" } else { "CREW" },
            1,
            if id.is_sutra() { sutra_border } else { muted },
        );

        // 1. 128px 3/4 resting gaze portrait (shows spherical projection + nose protrusion)
        let mut turn_in = HeadCaseMotionInput::calm(id, 0.85, true);
        turn_in.pointer_xy = Some((0.55, -0.14));
        let turn_img = composite_head_case_live(&turn_in, 128, 1.0, true);
        blit_rgba_over(&mut sheet, &turn_img, cx + 10, cy + 28);

        // 2. 128px active click/emote signature power portrait (with bespoke FX + comic badge)
        let mut power_in = HeadCaseMotionInput::calm(id, 1.35, true);
        power_in.power_t = Some(0.45);
        power_in.emote_k = 0.90;
        power_in.pointer_xy = Some((-0.24, -0.08));
        let power_pose = sample_head_case_pose(&power_in);
        let power_img = composite_head_case_pose(&power_pose, 128, 1.0, true, true);
        blit_rgba_over(&mut sheet, &power_img, cx + 148, cy + 28);

        // 3. Bottom micro-strip: 48px calm + 38px waiting + 38px asleep + wire token
        let calm_48 = composite_head_case_live(&HeadCaseMotionInput::calm(id, 0.0, false), 48, 1.0, true);
        let wait_38 = composite_head_case_live(
            &HeadCaseMotionInput::calm(id, 0.6, false).with_mood(AvatarMood::Waiting),
            38,
            1.0,
            true,
        );
        let sleep_38 = composite_head_case_live(
            &HeadCaseMotionInput::calm(id, 0.0, false).with_mood(AvatarMood::Asleep),
            38,
            1.0,
            true,
        );
        blit_rgba_over(&mut sheet, &calm_48, cx + 12, cy + 162);
        blit_rgba_over(&mut sheet, &wait_38, cx + 68, cy + 167);
        blit_rgba_over(&mut sheet, &sleep_38, cx + 114, cy + 167);
        draw_ascii_text(&mut sheet, cx + 160, cy + 184, id.wire_id(), 1, muted);
    }

    if let Some(parent) = out_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    sheet
        .save(out_path)
        .expect("save Head Cases 30-character contact sheet PNG");
}
