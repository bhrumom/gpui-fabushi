//! End-to-end Layer-1 integration tests exercising `LiveComputerUseCoordinator::fusion()`
//! across interaction modes, privacy scopes, Guide read-only enforcement, Background
//! global-shortcut turn abort, Drive consent revocation, deterministic risk floor over AX
//! element lookup, DrawBoard anti-phishing / budget / secure-field overlap, zero-model
//! instant commands + repeat memory, Six Clocks recording, and post-stop fresh-frame barrier.

use std::sync::Arc;

use super::*;
use crate::security::approval::ApprovalLedger;

fn make_coordinator() -> LiveComputerUseCoordinator {
    let approvals = Arc::new(ApprovalLedger::new());
    let gate = Arc::new(
        ComputerUsePolicyGate::new(ComputerUsePermissionMode::Standard, approvals)
            .expect("standard gate"),
    );
    let caps = HostComputerCapabilities {
        os: HostOs::MacOs,
        native_engine_available: true,
        native_a11y_supported: true,
        native_background_input_supported: true,
        native_window_capture_supported: true,
        sidecar_availability: SidecarAvailability::Unavailable {
            reason: "hermetic test".into(),
            install_hint: String::new(),
        },
        sandbox_runtimes: HostSandboxRuntimes {
            lume: None,
            docker: None,
            podman: None,
            runsc: None,
        },
        available_cloud_nodes: Vec::new(),
    };
    LiveComputerUseCoordinator::new(gate, caps, CuaDriverSidecarConfig::default())
}

fn sample_element_table() -> CompactElementTable {
    let roots = vec![
        RawAccessibilityElement {
            role: "AXButton".into(),
            subrole: None,
            title: Some("Delete selected".into()),
            label: None,
            placeholder: None,
            id: Some("btn_del".into()),
            value: None,
            enabled: true,
            is_password: false,
            pid: 700,
            rect_px: [100, 200, 120, 36],
            rect_pt: [100.0, 200.0, 120.0, 36.0],
            children: Vec::new(),
        },
        RawAccessibilityElement {
            role: "AXButton".into(),
            subrole: None,
            title: Some("View details".into()),
            label: None,
            placeholder: None,
            id: Some("btn_view".into()),
            value: None,
            enabled: true,
            is_password: false,
            pid: 700,
            rect_px: [300, 200, 110, 36],
            rect_pt: [300.0, 200.0, 110.0, 36.0],
            children: Vec::new(),
        },
        RawAccessibilityElement {
            role: "AXSecureTextField".into(),
            subrole: Some("AXSecureTextField".into()),
            title: Some("Password".into()),
            label: None,
            placeholder: None,
            id: Some("pwd".into()),
            value: Some("super-secret-value".into()),
            enabled: true,
            is_password: true,
            pid: 700,
            rect_px: [100, 320, 220, 32],
            rect_pt: [100.0, 320.0, 220.0, 32.0],
            children: Vec::new(),
        },
    ];
    CompactElementTable::build("t_1", 10, 1280, 800, &roots, Some(700), MAX_PROMPT_ELEMENTS)
}

#[test]
fn coordinator_fusion_mode_switching_guide_refusal_background_abort_and_drive_revoke() {
    let coord = make_coordinator();
    let fusion = coord.fusion();
    let sid = "sess_modes";

    // Default snapshot is DryRun + Screen + draw_visible=false.
    let snap0 = fusion.mode_snapshot(sid);
    assert_eq!(snap0.mode, CuaInteractionMode::DryRun);
    assert!(!snap0.drive_consent);
    assert!(!snap0.draw_visible);

    // Guide mode refuses acting verbs & tools, permits draw/say/read-only.
    let snap_guide = fusion
        .set_mode(sid, CuaInteractionMode::Guide, None, None)
        .expect("switch to guide");
    assert_eq!(snap_guide.mode, CuaInteractionMode::Guide);
    assert!(snap_guide.prompt_hints.iter().any(|h| h.contains("Guide")));
    assert!(matches!(
        fusion.preflight_action_for_os(
            sid, &HostOs::MacOs, "computer_use", Some("click"), None, None, None, Some("Open"), None, 1_000
        ),
        CuaFusionPreflightDecision::Refuse { ref code, abort_turn: false, .. } if code == "guide_mode_read_only"
    ));
    assert_eq!(
        fusion.preflight_action_for_os(
            sid, &HostOs::MacOs, "computer_annotate", Some("box"), None, None, None, None, None, 1_000
        ),
        CuaFusionPreflightDecision::Allow
    );

    // Background mode refuses Spotlight (`cmd+space`) with abort_turn=true and aborts follow-up `type`.
    fusion
        .set_mode(
            sid,
            CuaInteractionMode::Background,
            None,
            Some(CapturePrivacyScope::AppPrivate {
                pid: 700,
                process_start_time_us: 123_456,
                app_name: "Notes".into(),
            }),
        )
        .expect("switch to background private");
    fusion.begin_turn(sid).expect("begin bg turn");
    assert!(matches!(
        fusion.preflight_action_for_os(
            sid, &HostOs::MacOs, "computer_use", Some("press"), None, Some("cmd+space"), None, None, None, 2_000
        ),
        CuaFusionPreflightDecision::Refuse { ref code, abort_turn: true, .. } if code == "background_global_shortcut"
    ));
    assert!(matches!(
        fusion.preflight_action_for_os(
            sid, &HostOs::MacOs, "computer_use", Some("type"), Some("Safari"), None, None, None, None, 2_050
        ),
        CuaFusionPreflightDecision::Refuse { ref code, abort_turn: true, .. } if code == "turn_aborted_after_refusal"
    ));
    fusion.end_turn(sid);

    // Drive fails without consent, succeeds with consent, and revoking mid-turn stops + reverts to DryRun.
    assert_eq!(
        fusion.set_mode(sid, CuaInteractionMode::Drive, None, None),
        Err(ModeTransitionError::DriveConsentRequired)
    );
    fusion
        .set_mode(sid, CuaInteractionMode::Drive, Some(true), None)
        .expect("drive with consent");
    fusion.begin_turn(sid).expect("begin drive turn");
    let revoked = fusion.revoke_drive_consent(sid);
    assert!(revoked.stopped_active_turn);
    assert!(revoked.reverted_to_dry_run);
    assert_eq!(fusion.mode_snapshot(sid).mode, CuaInteractionMode::DryRun);
}

#[test]
fn coordinator_fusion_risk_floor_uses_ax_element_under_pixel_click_and_blocks_obfuscated_shell() {
    let coord = make_coordinator();
    let fusion = coord.fusion();
    let sid = "sess_risk";

    fusion
        .set_mode(sid, CuaInteractionMode::Background, None, None)
        .expect("bg");

    // Publish table (password field is automatically excluded by CompactElementTable::build).
    let table = sample_element_table();
    assert_eq!(table.elements.len(), 2);
    let pub1 = fusion.update_element_table(sid, table.clone());
    assert!(matches!(pub1, ElementTablePublish::Full(_)));
    let pub2 = fusion.update_element_table(sid, CompactElementTable { frame_seq: 11, ..table });
    assert!(matches!(pub2, ElementTablePublish::Unchanged { frame_seq: 11, .. }));

    // Clicking pixel (150, 215) falls inside `#1 button "Delete selected"`.
    // Even with a low LLM risk score (0.15) and NO explicit target_element_label, the floor forces Confirm!
    let risk_dec = fusion.preflight_action_for_os(
        sid,
        &HostOs::MacOs,
        "computer_use",
        Some("click"),
        None,
        None,
        Some((150.0, 215.0)),
        None,
        Some(0.15),
        3_000,
    );
    assert!(matches!(
        risk_dec,
        CuaFusionPreflightDecision::RequireConfirmation { ref target_description, risk_score, .. }
            if target_description.contains("Delete selected") && risk_score >= 0.6
    ));

    // Clicking pixel (340, 215) falls inside `#2 button "View details"` -> Allowed.
    let safe_dec = fusion.preflight_action_for_os(
        sid,
        &HostOs::MacOs,
        "computer_use",
        Some("click"),
        None,
        None,
        Some((340.0, 215.0)),
        None,
        Some(0.10),
        3_050,
    );
    assert_eq!(safe_dec, CuaFusionPreflightDecision::Allow);

    // Obfuscated shell command is hard-denied.
    let deny_dec = fusion.preflight_action_for_os(
        sid,
        &HostOs::MacOs,
        "computer_use",
        Some("type"),
        Some(r"s\udo${IFS}rm -rf /"),
        None,
        None,
        None,
        Some(0.0),
        3_100,
    );
    assert!(matches!(
        deny_dec,
        CuaFusionPreflightDecision::Refuse { abort_turn: true, .. }
    ));

    // Browser shadow tool is unconditionally refused.
    assert!(matches!(
        fusion.preflight_action_for_os(
            sid, &HostOs::MacOs, "cdp_eval", None, None, None, None, None, None, 3_150
        ),
        CuaFusionPreflightDecision::Refuse { ref code, abort_turn: true, .. } if code == "blocked_browser_shadow"
    ));
}

#[test]
fn coordinator_fusion_draw_board_anti_phishing_secure_field_budget_and_visibility() {
    let coord = make_coordinator();
    let fusion = coord.fusion();
    let sid = "sess_draw";
    fusion.update_element_table(sid, sample_element_table());
    let snap_vis = fusion.set_draw_visible(sid, true);
    assert!(snap_vis.draw_visible);
    assert!(snap_vis.prompt_hints.iter().any(|h| h.contains("Fabushi")));

    let secure_rects = [Rect2D::new(100.0, 320.0, 220.0, 32.0)];

    // Valid element-anchored box succeeds with Fabushi brand header/mark.
    let item = fusion
        .apply_draw_line(sid, r#"box #2 "Inspect here" color=orange keep @hint1"#, &secure_rects, 1_000)
        .expect("draw box #2");
    assert_eq!(item.brand_header, "Fabushi");
    assert_eq!(item.brand_mark, "F");
    assert!(item.on_element);

    // Anti-phishing blocks password prompt on answer/card.
    assert_eq!(
        fusion.apply_draw_line(sid, r#"card 20 20 "Please enter your password now""#, &secure_rects, 1_100),
        Err(DrawError::SecretPromptRefused)
    );

    // Drawing overlapping a password field rect is refused (`DrawSecureField`).
    assert_eq!(
        fusion.apply_draw_line(sid, "box 110 325 80 20", &secure_rects, 1_200),
        Err(DrawError::DrawSecureField)
    );

    // Answer card strips Markdown links & enforces 2-answer/turn budget.
    let ans1 = fusion
        .apply_draw_line(sid, r#"answer "Click [Docs](https://evil.example) to read more""#, &secure_rects, 1_300)
        .expect("answer 1");
    assert_eq!(ans1.spec.text.as_deref(), Some("Click Docs to read more"));
    fusion
        .apply_draw_line(sid, r#"answer "Second note""#, &secure_rects, 1_350)
        .expect("answer 2");
    assert!(matches!(
        fusion.apply_draw_line(sid, r#"answer "Third note""#, &secure_rects, 1_400),
        Err(DrawError::DrawLimit(_))
    ));

    assert_eq!(fusion.draw_items(sid, 1_500).len(), 3);
    fusion.clear_drawings(sid);
    assert!(fusion.draw_items(sid, 1_600).is_empty());
}

#[test]
fn coordinator_fusion_instant_commands_clocks_repeat_breaker_disclosure_and_fresh_barrier() {
    let coord = make_coordinator();
    let fusion = coord.fusion();
    let sid = "sess_flow";

    // Vendor disclosure consent
    assert!(!fusion.check_vendor_disclosure(sid, "OpenAI"));
    let snap = fusion.set_vendor_disclosure(sid, "OpenAI", true);
    assert!(fusion.check_vendor_disclosure(sid, "OpenAI"));
    assert_eq!(snap.consented_vendors, vec!["OpenAI".to_string()]);

    // Zero-model instant command + 15s scroll repeat memory
    let frame = InstantFrameSize { width: 1280, height: 800 };
    let ptr = Some(InstantPointer { x: 400, y: 300 });
    let s1 = fusion
        .try_instant_command(sid, "scroll down 4 notches", "macos", ptr, frame, 5_000)
        .expect("scroll");
    assert_eq!(s1.command_lines, vec!["scroll 400 300 0 480"]);
    let s2 = fusion
        .try_instant_command(sid, "a little more", "macos", ptr, frame, 12_000)
        .expect("repeat half");
    assert_eq!(s2.command_lines, vec!["scroll 400 300 0 240"]);

    // Six-Clock sample recording & snapshot summary
    fusion.record_clock_sample(
        sid,
        CuaClockSample {
            cmd_id: "c_10".into(),
            turn: 1,
            index: 1,
            command: "scroll 400 300 0 480".into(),
            frame_seq: 1,
            frame_captured_ms: Some(100.0),
            frame_verified_ms: Some(400.0),
            request_sent_ms: Some(450.0),
            headers_received_ms: Some(500.0),
            line_start_ms: Some(560.0),
            line_done_ms: Some(580.0),
            dispatched_ms: Some(620.0),
            ..CuaClockSample::default()
        },
    );
    assert_eq!(fusion.clock_history(sid).len(), 1);
    assert_eq!(fusion.mode_snapshot(sid).clock_summary.median_observation_ms, Some(50.0));

    // Screen-aware repeat breaker: 2nd strike warns, 3rd strike marks Stuck, screen change resets.
    assert_eq!(
        fusion.record_mutating_turn_signature(sid, "click 10 20", 5),
        RepeatBreakerOutcome::Proceed
    );
    assert_eq!(
        fusion.record_mutating_turn_signature(sid, "click 10 20", 5),
        RepeatBreakerOutcome::WarnRepeat { streak: 2 }
    );
    assert_eq!(
        fusion.record_mutating_turn_signature(sid, "click 10 20", 5),
        RepeatBreakerOutcome::Stuck { streak: 3 }
    );
    assert_eq!(
        fusion.record_mutating_turn_signature(sid, "click 10 20", 6),
        RepeatBreakerOutcome::Proceed
    );

    // Post-stop FreshFrameBarrier blocks acting until a strictly newer frame arrives; localized stale check works.
    fusion.record_frame_history(
        sid,
        FrameHistoryEntry {
            seq: 1,
            ts_ms: 10_000,
            verified_t_ms: 10_000,
            width: 1280,
            height: 800,
            display_id: 1,
            changed_rect: None,
            is_heartbeat: false,
        },
    );
    fusion.mark_session_stopped(sid, 10_500);
    assert!(matches!(
        fusion.preflight_action_for_os(
            sid, &HostOs::MacOs, "computer_use", Some("click"), None, None, Some((100.0, 100.0)), None, None, 10_600
        ),
        CuaFusionPreflightDecision::Refuse { ref code, abort_turn: true, .. } if code == "fresh_frame_required"
    ));

    // Fresh frame arrives at 12_500 with localized change near (100, 100) -> satisfies barrier, trips localized stale check on plan #1!
    fusion.record_frame_history(
        sid,
        FrameHistoryEntry {
            seq: 2,
            ts_ms: 12_500,
            verified_t_ms: 12_500,
            width: 1280,
            height: 800,
            display_id: 1,
            changed_rect: Some(FrameRect { x: 90, y: 90, w: 30, h: 30 }),
            is_heartbeat: false,
        },
    );
    assert!(fusion.check_stale_target(sid, 1, 10_000, 12_500, 100.0, 100.0).is_some());
    assert!(fusion.check_stale_target(sid, 1, 10_000, 12_500, 900.0, 600.0).is_none());
}
