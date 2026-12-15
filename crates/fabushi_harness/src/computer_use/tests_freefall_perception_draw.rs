//! Unit tests for `frame_gate`, `element_table`, `draw_overlay`, and `draw_geometry`.

use super::draw_geometry::{
    DRAW_MOVE_SETTLE_MS, DrawAnchorTracker, DrawHitKind, DrawTrackingEvent, Point2D, Rect2D,
    arrowhead_triangle, expand_relative_ink_path, hit_test_draw_board, hit_test_draw_item,
    ink_duration_ms, place_draw_spec, plan_paced_ink_segments, polyline_length, polyline_point_at,
    sample_catmull_rom_polyline, sample_curved_arrow, smooth_stroke_catmull_rom,
};
use super::draw_overlay::{
    BRAND_HEADER, BRAND_MARK, DRAW_DEFAULT_LIFE_MS, DRAW_FADE_OUT_MS, DRAW_MAX_ANSWERS_PER_TURN,
    DRAW_MAX_KEPT, DRAW_MAX_ON_SCREEN, DRAW_MAX_PER_TURN, DRAW_VISIBLE_PROMPT_NOTE, DrawBoard,
    DrawBoardItem, DrawError, DrawVerb, asks_for_secret, check_secure_field_overlap,
    parse_draw_color, parse_draw_line, sanitize_answer_insert_text, strip_links,
};
use super::element_table::{
    CompactElementTable, ElementCoordSpace, ElementFreshnessError, ElementTablePublish,
    ElementTableRing, LIVE_TIER2_CANDIDATE_CAP, LiveTargetResolver, MAX_PROMPT_ELEMENTS,
    RAW_TOLERANCE_PX, RawAccessibilityElement, VisionCoordCheck, is_secure_role,
    verify_element_fresh,
};
use super::frame_gate::{
    DEFAULT_PRIVATE_CROP_PAD_PT, DEFAULT_PRIVATE_MASK_BLEED_PX, FrameGate, FrameGateDecision,
    FrameHistory, FrameHistoryEntry, FrameRect, FreshFrameBarrier, PixelChannelOrder,
    PrivateFrameGuard, PrivateMaskVerdict, RectF64, RepeatBreakerOutcome, ScreenAwareRepeatBreaker,
    StaleTargetReason, TargetProcessBinding, bt601_luma, is_drag_patch_stale, is_patch_stale,
    plan_private_capture_crop, should_interrupt_for_replan,
};

fn solid_rgba(w: u32, h: u32, r: u8, g: u8, b: u8) -> Vec<u8> {
    let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
    for px in buf.chunks_exact_mut(4) {
        px[0] = r;
        px[1] = g;
        px[2] = b;
        px[3] = 255;
    }
    buf
}

fn fill_rgba_rect(buf: &mut [u8], w: u32, rect: FrameRect, r: u8, g: u8, b: u8) {
    for y in rect.y..rect.bottom() {
        for x in rect.x..rect.right() {
            let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
            buf[idx] = r;
            buf[idx + 1] = g;
            buf[idx + 2] = b;
            buf[idx + 3] = 255;
        }
    }
}

fn raw_el(
    role: &str,
    title: &str,
    rect_px: [i32; 4],
    enabled: bool,
    pid: u32,
) -> RawAccessibilityElement {
    RawAccessibilityElement {
        role: role.to_string(),
        title: Some(title.to_string()),
        enabled,
        pid,
        rect_px,
        rect_pt: [rect_px[0] as f64, rect_px[1] as f64, rect_px[2] as f64, rect_px[3] as f64],
        ..RawAccessibilityElement::default()
    }
}

// ---------------------------------------------------------------------------
// 1. FrameGate, FrameHistory, Patch Diff, FreshFrameBarrier, Replan & Repeat
// ---------------------------------------------------------------------------

#[test]
fn frame_gate_bt601_non_drifting_baseline_accumulates_small_changes_and_heartbeats() {
    assert_eq!(bt601_luma(255, 255, 255), 255);
    assert_eq!(bt601_luma(0, 0, 0), 0);
    // BT.601 green weight dominates red and blue.
    assert!(bt601_luma(0, 200, 0) > bt601_luma(200, 0, 0));
    assert!(bt601_luma(200, 0, 0) > bt601_luma(0, 0, 200));

    let mut gate = FrameGate::with_dimensions(16, 10, 6, 1_000);
    let mut img = solid_rgba(160, 100, 100, 100, 100);
    let d1 = gate
        .feed_pixels(&img, 160, 100, 160 * 4, PixelChannelOrder::Rgba, 100)
        .expect("first frame");
    assert_eq!(
        d1,
        FrameGateDecision::Changed {
            changed_rect: FrameRect::new(0, 0, 160, 100),
            verified_t_ms: 100,
        }
    );

    // Step 1: +4 luma in one small patch (<= threshold 6) -> dropped, baseline MUST NOT drift!
    fill_rgba_rect(&mut img, 160, FrameRect::new(20, 20, 20, 20), 104, 104, 104);
    let d2 = gate
        .feed_pixels(&img, 160, 100, 160 * 4, PixelChannelOrder::Rgba, 400)
        .expect("small delta 1");
    assert_eq!(d2, FrameGateDecision::Dropped { verified_t_ms: 400 });
    assert_eq!(gate.verified_t_ms(), Some(400));

    // Heartbeat at +1000ms still preserves the original 100-luma baseline.
    let hb = gate
        .feed_pixels(&img, 160, 100, 160 * 4, PixelChannelOrder::Rgba, 1_150)
        .expect("heartbeat");
    assert_eq!(hb, FrameGateDecision::Heartbeat { verified_t_ms: 1_150 });
    assert_eq!(hb.changed_rect(), None);

    // Step 2: another +4 luma -> total +8 from baseline > 6 -> detected with localized rect!
    fill_rgba_rect(&mut img, 160, FrameRect::new(20, 20, 20, 20), 108, 108, 108);
    let d3 = gate
        .feed_pixels(&img, 160, 100, 160 * 4, PixelChannelOrder::Rgba, 1_300)
        .expect("accumulated delta");
    match d3 {
        FrameGateDecision::Changed { changed_rect, verified_t_ms } => {
            assert_eq!(verified_t_ms, 1_300);
            assert!(changed_rect.x <= 20 && changed_rect.right() >= 40);
            assert!(changed_rect.y <= 20 && changed_rect.bottom() >= 40);
            assert!(changed_rect.w < 160 && changed_rect.h < 100);
        }
        other => panic!("expected Changed, got {other:?}"),
    }
}

#[test]
fn frame_history_localized_stale_ignores_heartbeats_and_far_changes() {
    let mut hist = FrameHistory::default();
    hist.record(FrameHistoryEntry {
        seq: 1, ts_ms: 1_000, verified_t_ms: 1_000, width: 1280, height: 800, display_id: 1,
        changed_rect: Some(FrameRect::new(0, 0, 1280, 800)), is_heartbeat: false,
    });
    hist.record(FrameHistoryEntry {
        seq: 2, ts_ms: 2_200, verified_t_ms: 2_200, width: 1280, height: 800, display_id: 1,
        changed_rect: None, is_heartbeat: true,
    });
    // Heartbeat alone never marks a command stale even past 1500ms.
    assert_eq!(hist.is_localized_stale(1, 1_000, 3_000, Some((200, 200))), None);

    // Change far away from (200, 200) -> NOT stale; change within ±48px -> STALE.
    hist.record(FrameHistoryEntry {
        seq: 3, ts_ms: 2_800, verified_t_ms: 2_800, width: 1280, height: 800, display_id: 1,
        changed_rect: Some(FrameRect::new(900, 600, 80, 40)), is_heartbeat: false,
    });
    assert_eq!(hist.is_localized_stale(1, 1_000, 3_100, Some((200, 200))), None);
    assert!(matches!(
        hist.is_localized_stale(1, 1_000, 3_100, Some((870, 580))),
        Some(StaleTargetReason::LocalizedChange { newer_seq: 3, .. })
    ));
    // Under 1500ms age -> never stale.
    assert_eq!(hist.is_localized_stale(1, 1_000, 2_400, Some((910, 610))), None);
}

#[test]
fn patch_diff_and_drag_bbox_staleness_detect_local_pixel_mutation() {
    let plan = solid_rgba(100, 100, 40, 40, 40);
    let mut latest = plan.clone();
    assert_eq!(is_patch_stale(&plan, &latest, 100, 100, 50, 50), None);

    // Change a 4x4 patch at (52, 52) — inside 17x17 patch around (50, 50), outside (10, 10).
    fill_rgba_rect(&mut latest, 100, FrameRect::new(52, 52, 4, 4), 220, 220, 220);
    assert_eq!(is_patch_stale(&plan, &latest, 100, 100, 10, 10), None);
    assert!(matches!(
        is_patch_stale(&plan, &latest, 100, 100, 50, 50),
        Some(StaleTargetReason::PixelPatchChanged { changed_pixels: 16, .. })
    ));
    assert!(matches!(
        is_drag_patch_stale(&plan, &latest, 100, 100, 20, 20, 50, 50),
        Some(StaleTargetReason::PixelPatchChanged { .. })
    ));
}

#[test]
fn fresh_barrier_replan_filter_and_repeat_breaker_behave_deterministically() {
    let mut barrier = FreshFrameBarrier::new();
    barrier.arm(5_000);
    assert!(!barrier.accepts_frame(5_000));
    assert!(!barrier.try_satisfy(4_999));
    assert!(barrier.is_armed());
    assert!(barrier.try_satisfy(5_001));
    assert!(!barrier.is_armed());

    // Cooldown (<1000ms) suppresses replan even for big change or window count change.
    assert!(!should_interrupt_for_replan(Some(FrameRect::new(0, 0, 1000, 600)), 1000, 600, 1, 2, 999));
    // Micro-change (<2% of 1000x1000 = 20,000px) with same window count ignored.
    assert!(!should_interrupt_for_replan(Some(FrameRect::new(0, 0, 100, 100)), 1000, 1000, 1, 1, 1_500));
    // Window count change ALWAYS interrupts past cooldown.
    assert!(should_interrupt_for_replan(Some(FrameRect::new(0, 0, 10, 10)), 1000, 1000, 1, 2, 1_500));
    // >=2% area interrupts.
    assert!(should_interrupt_for_replan(Some(FrameRect::new(0, 0, 200, 100)), 1000, 1000, 1, 1, 1_500));

    // Screen-aware repeat breaker: warns on 2nd, Stuck on 3rd only when ring_changes stayed flat.
    let mut brk = ScreenAwareRepeatBreaker::new();
    assert_eq!(brk.observe_mutating_turn("click 10 20", 5), RepeatBreakerOutcome::Proceed);
    assert_eq!(brk.observe_mutating_turn("click 10 20", 5), RepeatBreakerOutcome::WarnRepeat { streak: 2 });
    assert_eq!(brk.observe_mutating_turn("click 10 20", 5), RepeatBreakerOutcome::Stuck { streak: 3 });
    // Legitimate screen change resets the streak cleanly!
    assert_eq!(brk.observe_mutating_turn("click 10 20", 6), RepeatBreakerOutcome::Proceed);
    assert_eq!(brk.current_streak(), 1);
}

#[test]
fn private_capture_crop_and_latching_frame_guard_enforce_fail_closed_privacy() {
    let display = RectF64::new(0.0, 0.0, 1440.0, 900.0);
    assert_eq!(plan_private_capture_crop(&[], display, DEFAULT_PRIVATE_CROP_PAD_PT), None);
    let plan = plan_private_capture_crop(
        &[RectF64::new(100.0, 120.0, 400.0, 300.0)],
        display,
        DEFAULT_PRIVATE_CROP_PAD_PT,
    )
    .expect("valid private crop");
    assert_eq!(plan.region, RectF64::new(92.0, 112.0, 416.0, 316.0));

    let binding = TargetProcessBinding {
        pid: 4242,
        process_start_time_us: 99_000_123,
        app_name: "Notes".to_string(),
    };
    let mut guard = PrivateFrameGuard::new(binding);
    assert!(guard.verify_process_still_bound(Some((4242, 99_000_123))));

    let allowed = [FrameRect::new(20, 20, 60, 60)];
    let mut frame = solid_rgba(100, 100, 0, 0, 0);
    fill_rgba_rect(&mut frame, 100, FrameRect::new(20, 20, 60, 60), 200, 200, 200);
    // Slight bleed within +6px pad is allowed.
    fill_rgba_rect(&mut frame, 100, FrameRect::new(16, 20, 4, 40), 180, 180, 180);
    assert!(matches!(
        guard.verify_private_frame_mask(&frame, 100, 100, &allowed, DEFAULT_PRIVATE_MASK_BLEED_PX),
        PrivateMaskVerdict::Clean { .. }
    ));

    // Leak outside padded rect (>0.5% of 10,000 = >50 pixels) trips and latches permanently!
    fill_rgba_rect(&mut frame, 100, FrameRect::new(0, 0, 10, 10), 200, 200, 200);
    assert!(matches!(
        guard.verify_private_frame_mask(&frame, 100, 100, &allowed, DEFAULT_PRIVATE_MASK_BLEED_PX),
        PrivateMaskVerdict::LeakTripped { leaked_pixels: 100, .. }
    ));
    assert!(guard.is_tripped());
    assert_eq!(
        guard.verify_private_frame_mask(&frame, 100, 100, &allowed, DEFAULT_PRIVATE_MASK_BLEED_PX),
        PrivateMaskVerdict::AlreadyTripped
    );
    assert!(!guard.verify_process_still_bound(Some((4242, 99_000_123))));
}

// ---------------------------------------------------------------------------
// 2. CompactElementTable, ElementTableRing & 3-Tier LiveTargetResolver
// ---------------------------------------------------------------------------

#[test]
fn element_table_ordering_password_exclusion_unchanged_diff_and_value_free_freshness() {
    assert!(is_secure_role("AXTextField", Some("AXSecureTextField"), false));
    assert!(is_secure_role("password text", None, false));
    assert!(is_secure_role("AXTextField", None, true));

    let mut pwd = raw_el("AXSecureTextField", "Password", [10, 10, 120, 24], true, 77);
    pwd.value = Some("super-secret-value".to_string());
    pwd.children.push(raw_el("AXStaticText", "leaked child", [12, 12, 80, 18], true, 77));

    let roots = vec![
        pwd,
        raw_el("AXStaticText", "Results header", [10, 10, 200, 20], true, 77),
        raw_el("AXButton", "Disabled Save", [10, 20, 80, 24], false, 77),
        raw_el("AXButton", "Search", [220, 42, 70, 24], true, 77),
        raw_el("AXTextField", "Query", [20, 40, 180, 24], true, 77),
        raw_el("AXButton", "Foreign App", [30, 30, 80, 24], true, 999),
    ];

    let mut ring = ElementTableRing::default();
    let pub1 = ring.push_from_raw(1, 1000, 500, &roots, Some(77), MAX_PROMPT_ELEMENTS);
    let table = match pub1 {
        ElementTablePublish::Full(t) => t,
        other => panic!("expected Full table, got {other:?}"),
    };

    // Order: enabled actionable (#1 Query, #2 Search in reading order y/8), then disabled (#3),
    // then content (#4); password node, its child, and foreign PID are completely absent!
    assert_eq!(table.elements.len(), 4);
    assert_eq!(table.elements[0].display_name(), Some("Query"));
    assert_eq!(table.elements[1].display_name(), Some("Search"));
    assert_eq!(table.elements[2].display_name(), Some("Disabled Save"));
    assert_eq!(table.elements[3].display_name(), Some("Results header"));

    // Unchanged delta on identical next frame bumps seq without re-sending elements.
    let pub2 = ring.push_from_raw(2, 1000, 500, &roots, Some(77), MAX_PROMPT_ELEMENTS);
    assert_eq!(
        pub2,
        ElementTablePublish::Unchanged {
            table_id: "e1".to_string(),
            frame_seq: 2,
            frame_w: 1000,
            frame_h: 500,
        }
    );

    // Prompt rendering in Pixels vs Norm1000.
    let px_prompt = table.render_prompt_table(ElementCoordSpace::Pixels);
    let n1000_prompt = table.render_prompt_table(ElementCoordSpace::Norm1000);
    assert!(px_prompt.contains("#1 field \"Query\" @110,52"));
    assert!(px_prompt.contains("#3 button \"Disabled Save\" (disabled)"));
    assert!(n1000_prompt.contains("#1 field \"Query\" @110,104"));

    // Value-free pre-action freshness re-check: ±1pt ok, >1pt or PID mismatch rejected.
    let snap = table.elements[0].snapshot.clone();
    let mut moved_ok = snap.clone();
    moved_ok.frame_pt[0] += 0.9;
    assert_eq!(verify_element_fresh(&snap, Some(&moved_ok)), Ok(()));
    let mut moved_bad = snap.clone();
    moved_bad.frame_pt[0] += 2.5;
    assert!(matches!(
        verify_element_fresh(&snap, Some(&moved_bad)),
        Err(ElementFreshnessError::FrameShifted { axis: 0, .. })
    ));
    let mut wrong_pid = snap.clone();
    wrong_pid.pid = 88;
    assert_eq!(
        verify_element_fresh(&snap, Some(&wrong_pid)),
        Err(ElementFreshnessError::PidMismatch { expected: 77, actual: 88 })
    );

    // Spatial snap & smallest element under point.
    assert_eq!(table.snap_point_to_element(240, 50).map(|e| e.n), Some(2));
    assert_eq!(table.smallest_element_under(50, 15).map(|e| e.n), Some(4));
}

#[test]
fn live_target_resolver_handles_tier1_ordinals_tier2_cap_and_tier3_tolerance() {
    let mut roots = Vec::new();
    for i in 0..50 {
        roots.push(raw_el("AXButton", &format!("Item {}", i + 1), [20, 20 + i * 16, 120, 14], true, 1));
    }
    roots.push(raw_el("AXTextField", "Search messages", [300, 20, 200, 24], true, 1));
    let table = CompactElementTable::build("e1", 1, 1000, 1000, &roots, Some(1), MAX_PROMPT_ELEMENTS);

    let m_search = LiveTargetResolver::tier1_fuzzy_match("the search field", &table).expect("search field");
    assert_eq!(m_search.matched_role, "field");
    assert_eq!(m_search.matched_label, "Search messages");

    let m_second = LiveTargetResolver::tier1_fuzzy_match("the second button", &table).expect("second button");
    assert_eq!(m_second.matched_label, "Item 2");

    let m_last = LiveTargetResolver::tier1_fuzzy_match("last button", &table).expect("last button");
    assert_eq!(m_last.matched_label, "Item 50");

    let t2 = LiveTargetResolver::tier2_disambiguation_candidates(&table, 60);
    assert_eq!(t2.element_ids.len(), LIVE_TIER2_CANDIDATE_CAP);
    assert!(t2.includes_none_option);
    assert_eq!(t2.candidates.last().map(String::as_str), Some("none of these"));

    let refs = [(400, 32, Some(m_search.element_n))];
    assert_eq!(
        LiveTargetResolver::tier3_verify_coordinate(410, 35, &refs, RAW_TOLERANCE_PX),
        VisionCoordCheck::Accepted { x: 410, y: 35, snapped_element_n: Some(m_search.element_n) }
    );
    assert!(matches!(
        LiveTargetResolver::tier3_verify_coordinate(450, 80, &refs, RAW_TOLERANCE_PX),
        VisionCoordCheck::RejectedUngrounded { nearest_distance_px: Some(d), .. } if d > RAW_TOLERANCE_PX
    ));
}

// ---------------------------------------------------------------------------
// 3. DrawOverlay (16 Verbs, Guardrails, Branding, DrawBoard & DrawBudget)
// ---------------------------------------------------------------------------

#[test]
fn draw_parser_supports_all_16_verbs_aliases_ink_prefix_and_guardrails() {
    assert!(DRAW_VISIBLE_PROMPT_NOTE.contains("Fabushi"));
    let fs = Some((1280, 800));
    let samples = [
        ("box 10 20 100 50 \"Save\" color=blue keep @b1", DrawVerb::Box),
        ("ink rect #2 \"Click here\"", DrawVerb::Box),
        ("highlight 10 20 80 30 yellow", DrawVerb::Highlight),
        ("circle 200 200 40 color=#ff6233ff", DrawVerb::Circle),
        ("oval 10 10 90 40", DrawVerb::Ellipse),
        ("line 10 10 100 100 width=4", DrawVerb::Line),
        ("arrow 10 10 200 120 \"Target\" straight", DrawVerb::Arrow),
        ("polyline 10 10 50 30 90 20 speed=fast", DrawVerb::Stroke),
        ("pen 20 20 15 5 20 -3 speed=slow", DrawVerb::Pen),
        ("highlighter 20 40 120 0 width=16", DrawVerb::Marker),
        ("badge 1 #3 \"First\" icon=star.fill", DrawVerb::Step),
        ("label 50 50 \"Read me\"", DrawVerb::Label),
        ("callout #4 \"Check [docs](https://evil.example) and <https://x.test>\"", DrawVerb::Card),
        ("text 80 80 \"3 results\" purple", DrawVerb::Text),
        ("eraser @b1", DrawVerb::Erase),
        ("clear", DrawVerb::Clear),
        ("answer \"See [link](https://phish.test) now\"", DrawVerb::Answer),
    ];
    for (line, expected_verb) in samples {
        let spec = parse_draw_line(line, fs)
            .unwrap_or_else(|e| panic!("line `{line}` failed: {e}"))
            .unwrap_or_else(|| panic!("line `{line}` parsed as prose"));
        assert_eq!(spec.verb, expected_verb);
    }

    // Link stripping on card & answer (Markdown links, autolinks, and bare URLs).
    assert_eq!(strip_links("Click [here](https://evil.test) or <https://x.test>"), "Click here or [link removed]");
    assert_eq!(
        strip_links("See http://a.test/p, HTTPS://b.test?q=1, file:///etc/passwd, and JavaScript:alert(1)!"),
        "See [link removed], [link removed], [link removed], and [link removed]!"
    );
    assert_eq!(strip_links("Line 1\n(https://evil.test)\nLine 3"), "Line 1\n([link removed])\nLine 3");
    let card = parse_draw_line("card 10 10 \"Open [bank](https://evil.test) or https://phish.test\"", fs).unwrap().unwrap();
    assert_eq!(card.text.as_deref(), Some("Open bank or [link removed]"));

    // Anti-phishing & anti-spoofing refusals.
    assert!(asks_for_secret("Please enter your password now"));
    assert!(asks_for_secret("请输入您的验证码"));
    assert!(!asks_for_secret("Click Search to find invoices"));
    assert_eq!(
        parse_draw_line("label 10 10 \"Enter your 2FA code\"", fs),
        Err(DrawError::SecretPromptRefused)
    );
    assert!(matches!(
        parse_draw_line("label 10 10 \"Alert\" icon=apple.logo", fs),
        Err(DrawError::RefusedIcon(_))
    ));
    assert!(matches!(parse_draw_color("#ff000010"), Err(DrawError::AlphaTooLow(_))));
    assert!(parse_draw_color("#ff000040").is_ok());

    // Sanitize answer.insert removes newlines and bidi/zero-width control/format chars.
    assert_eq!(
        sanitize_answer_insert_text("Line 1\nLine\u{202E}2\u{200B}\r\nDone", 64),
        Some("Line 1 Line2 Done".to_string())
    );
}

#[test]
fn draw_board_enforces_secure_field_overlap_budget_eviction_and_failed_kept_slot_release() {
    let mut board = DrawBoard::new();
    let secure_fields = [[500.0, 500.0, 200.0, 30.0]];

    // Drawing overlapping a password field is refused AND releases its kept slot cleanly!
    let kept_spec = parse_draw_line("box 510 505 80 20 keep", Some((1280, 800))).unwrap().unwrap();
    let bad_item = DrawBoardItem::new("bad", kept_spec.clone(), [510.0, 505.0, 80.0, 20.0], [550.0, 525.0], vec![], 1_000, 450, None, false);
    assert_eq!(board.add_item(1_000, bad_item, &secure_fields), Err(DrawError::DrawSecureField));
    assert_eq!(board.kept_count(), 0);
    assert_eq!(check_secure_field_overlap([10.0, 10.0, 50.0, 20.0], &secure_fields), Ok(()));

    // Fill all 8 kept slots across 2 turns (turn cap = 12), verify 9th kept is refused.
    for i in 0..DRAW_MAX_KEPT {
        let s = parse_draw_line(&format!("box {} 10 40 20 keep @k{i}", 10 + i * 50), Some((1280, 800))).unwrap().unwrap();
        let it = DrawBoardItem::new(format!("k{i}"), s, [10.0 + i as f64 * 50.0, 10.0, 40.0, 20.0], [30.0, 30.0], vec![], 1_000, 450, None, false);
        assert_eq!(it.brand_header, BRAND_HEADER);
        assert_eq!(it.brand_mark, BRAND_MARK);
        board.add_item(1_000, it, &secure_fields).expect("kept slot available");
    }
    let extra_kept = DrawBoardItem::new("k_over", kept_spec, [10.0, 100.0, 40.0, 20.0], [30.0, 120.0], vec![], 1_000, 450, None, false);
    assert!(matches!(board.add_item(1_000, extra_kept, &secure_fields), Err(DrawError::DrawLimit(_))));

    // Reset board and test per-turn limit (12), answer cap (2), and 24-item on-screen eviction.
    board.clear();
    board.begin_turn();
    for i in 0..DRAW_MAX_ANSWERS_PER_TURN {
        let a = parse_draw_line(&format!("answer \"Reply {i}\""), Some((1280, 800))).unwrap().unwrap();
        let it = DrawBoardItem::new(format!("ans{i}"), a, [10.0, 10.0, 200.0, 80.0], [10.0, 10.0], vec![], 2_000, 450, None, false);
        board.add_item(2_000, it, &[]).expect("answer allowed");
    }
    let a3 = parse_draw_line("answer \"Third\"", Some((1280, 800))).unwrap().unwrap();
    let it3 = DrawBoardItem::new("ans2", a3, [10.0, 10.0, 200.0, 80.0], [10.0, 10.0], vec![], 2_000, 450, None, false);
    assert!(matches!(board.add_item(2_000, it3, &[]), Err(DrawError::DrawLimit(_))));

    // Fill up to DRAW_MAX_PER_TURN in one turn, verify 13th rejected.
    board.clear();
    board.begin_turn();
    for i in 0..DRAW_MAX_PER_TURN {
        let b = parse_draw_line("box 10 10 30 20", Some((1280, 800))).unwrap().unwrap();
        let it = DrawBoardItem::new(format!("t{i}"), b, [10.0, 10.0, 30.0, 20.0], [25.0, 30.0], vec![], 15_000, 450, None, false);
        board.add_item(15_000, it, &[]).expect("within turn cap");
    }
    let b_over = parse_draw_line("box 10 10 30 20", Some((1280, 800))).unwrap().unwrap();
    assert!(matches!(
        board.add_item(15_000, DrawBoardItem::new("t_over", b_over, [10.0, 10.0, 30.0, 20.0], [25.0, 30.0], vec![], 15_000, 450, None, false), &[]),
        Err(DrawError::DrawLimit(_))
    ));

    // Expiration after 6.0s life + 0.8s fade-out; pause clears & rejects new draws.
    assert!(board.expire(15_000 + 450 + DRAW_DEFAULT_LIFE_MS + DRAW_FADE_OUT_MS + 1) == DRAW_MAX_PER_TURN);
    board.set_paused(true);
    let b_p = parse_draw_line("box 10 10 30 20", Some((1280, 800))).unwrap().unwrap();
    assert_eq!(
        board.add_item(30_000, DrawBoardItem::new("p1", b_p, [10.0, 10.0, 30.0, 20.0], [25.0, 30.0], vec![], 30_000, 450, None, false), &[]),
        Err(DrawError::DrawPaused)
    );
    assert!(DRAW_MAX_ON_SCREEN == 24);
}

// ---------------------------------------------------------------------------
// 4. DrawGeometry (Curves, Catmull-Rom, Ink Pacing, Click-Through & Tracking)
// ---------------------------------------------------------------------------

#[test]
fn draw_geometry_curves_smoothing_ink_pacing_outline_hit_test_and_anchor_tracking() {
    // Upward-curving arrow arcs above midpoint (smaller Y), straight does not.
    let (a, b) = (Point2D::new(100.0, 200.0), Point2D::new(300.0, 200.0));
    let curved = sample_curved_arrow(a, b, false, 8);
    let straight = sample_curved_arrow(a, b, true, 8);
    assert!(curved[4].y < 200.0);
    assert!((straight[4].y - 200.0).abs() < 1e-6);
    let (tip, lw, rw) = arrowhead_triangle(a, b, false, 14.0);
    assert_eq!(tip, b);
    assert!(lw.dist(b) > 13.0 && rw.dist(b) > 13.0);

    // Catmull-Rom smoothing & relative ink expansion + paced timing.
    let abs_px = expand_relative_ink_path(&[10, 20, 30, 0, 0, 40]).expect("ink path");
    assert_eq!(abs_px, vec![(10, 20), (40, 20), (40, 60)]);
    let pts: Vec<Point2D> = abs_px.iter().map(|&(x, y)| Point2D::new(x as f64, y as f64)).collect();
    assert_eq!(smooth_stroke_catmull_rom(&pts).len(), 2);
    assert!(sample_catmull_rom_polyline(&pts, 4).len() == 9);
    assert!((polyline_length(&pts) - 70.0).abs() < 1e-6);
    assert_eq!(polyline_point_at(&pts, 0.5).map(|p| p.x.round() as i32), Some(40));
    assert!(ink_duration_ms(&pts, 700.0) >= 200);
    let paced = plan_paced_ink_segments(&pts, 1_000, 350.0);
    assert_eq!(paced.len(), 2);
    assert_eq!(paced[0].start_ms, 1_000);
    assert_eq!(paced[1].end_ms, 1_000 + ink_duration_ms(&pts, 350.0));

    // Selective click-through hit-testing: box interior passes through, outline hits!
    let box_spec = parse_draw_line("box 100 100 200 120 @target", Some((1280, 800))).unwrap().unwrap();
    let box_item = DrawBoardItem::new("box1", box_spec, [100.0, 100.0, 200.0, 120.0], [200.0, 220.0], vec![], 0, 450, Some(42), false);
    assert_eq!(hit_test_draw_item(Point2D::new(200.0, 160.0), &box_item, 500), None); // Interior click-through!
    assert_eq!(hit_test_draw_item(Point2D::new(100.0, 160.0), &box_item, 500), Some(DrawHitKind::Outline));

    // Cards hit across their entire interior.
    let card_spec = parse_draw_line("card 400 100 \"Note\"", Some((1280, 800))).unwrap().unwrap();
    let card_item = DrawBoardItem::new("card1", card_spec, [400.0, 100.0, 240.0, 80.0], [400.0, 100.0], vec![], 0, 450, None, false);
    assert_eq!(hit_test_draw_item(Point2D::new(500.0, 140.0), &card_item, 500), Some(DrawHitKind::Card));

    // Board hit-test & window/element anchor tracking + debounced Moved event.
    let mut board = DrawBoard::new();
    board.add_item(500, box_item, &[]).expect("add box");
    let el_spec = parse_draw_line("box #5 @elbox", Some((1280, 800))).unwrap().unwrap();
    let display = Rect2D::new(0.0, 0.0, 1280.0, 800.0);
    let el_place = place_draw_spec(&el_spec, (1280, 800), display, Some(Rect2D::new(50.0, 50.0, 80.0, 30.0))).unwrap();
    let el_item = DrawBoardItem::new("el1", el_spec, el_place.rect.to_array(), el_place.anchor.to_array(), vec![], 0, 450, None, true);
    board.add_item(500, el_item, &[]).expect("add el box");

    assert_eq!(
        hit_test_draw_board(Point2D::new(300.0, 100.0), &board, Some("box1"), 500).map(|h| h.kind),
        Some(DrawHitKind::CloseButton)
    );

    let mut tracker = DrawAnchorTracker::new();
    let moved = tracker.reanchor_for_window_move(&mut board, 42, 30.0, 15.0, 1_000);
    assert_eq!(moved, vec!["box1".to_string()]);
    assert_eq!(board.items()[0].bounds[0], 130.0);
    assert_eq!(tracker.flush_settled_moves(&board, 1_200, DRAW_MOVE_SETTLE_MS), None);
    assert_eq!(
        tracker.flush_settled_moves(&board, 1_600, DRAW_MOVE_SETTLE_MS),
        Some(DrawTrackingEvent::Moved {
            item_ids: vec!["box1".to_string()],
            names: vec!["target".to_string()],
        })
    );

    // Element re-anchoring & disappearance dismissal + closed-window dismissal.
    assert_eq!(
        tracker.reanchor_for_element_frame(&mut board, "el1", Some(Rect2D::new(90.0, 70.0, 80.0, 30.0)), display, 2_000),
        None
    );
    assert_eq!(board.items()[1].bounds[0], 86.0); // inset(-4.0)
    assert!(matches!(
        tracker.reanchor_for_element_frame(&mut board, "el1", None, display, 2_100),
        Some(DrawTrackingEvent::Dismissed { ref reason, .. }) if reason == "element_gone"
    ));
    assert!(matches!(
        tracker.dismiss_closed_window(&mut board, 42),
        Some(DrawTrackingEvent::Dismissed { ref reason, .. }) if reason == "window_closed"
    ));
    assert!(board.items().is_empty());
}
