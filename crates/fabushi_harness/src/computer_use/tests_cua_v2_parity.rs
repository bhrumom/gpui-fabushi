//! Unit tests for Wave 2B `trycua/cua` parity modules (`batch.rs`, `recovery_hint.rs`,
//! and `LiveComputerUseCoordinator` frame/batch-nudge wiring).

use std::sync::Arc;

use gpui_telegram_proto::computer_contracts::{
    ActionTarget, ComputerWindowStreamEventKind, InputDeliveryMode, WindowInfoDto,
};
use gpui_telegram_proto::remote_control_contracts::{
    AccessibilityNodeDto, StreamTargetKind, WindowStreamFrameDto,
};
use serde_json::json;

use super::*;
use crate::security::approval::ApprovalLedger;

fn make_test_coordinator() -> LiveComputerUseCoordinator {
    let gate = Arc::new(
        ComputerUsePolicyGate::new(
            ComputerUsePermissionMode::Standard,
            Arc::new(ApprovalLedger::new()),
        )
        .expect("standard gate"),
    );
    let caps = LiveComputerUseCoordinator::build_host_capabilities(
        true,
        true,
        true,
        true,
        SidecarAvailability::Unavailable {
            reason: "hermetic test".into(),
            install_hint: "none".into(),
        },
    );
    LiveComputerUseCoordinator::new(gate, caps, CuaDriverSidecarConfig::default())
}

#[test]
fn batch_plan_enforces_64_step_cap_blocks_browser_shadow_and_normalizes_steps() {
    let empty_err = CuaBatchExecutionPlan::compile(&CuaBatchRequest::default()).unwrap_err();
    assert_eq!(empty_err, CuaBatchValidationError::EmptySteps);

    let too_many_req = CuaBatchRequest {
        steps: (0..=MAX_CUA_BATCH_STEPS)
            .map(|_| CuaBatchStep {
                action: "wait".into(),
                wait_ms: Some(10),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    assert_eq!(
        CuaBatchExecutionPlan::compile(&too_many_req).unwrap_err(),
        CuaBatchValidationError::TooManySteps {
            got: MAX_CUA_BATCH_STEPS + 1,
            max: MAX_CUA_BATCH_STEPS,
        }
    );

    let shadow_req = CuaBatchRequest {
        steps: vec![CuaBatchStep {
            action: "browser_click".into(),
            x: Some(10),
            y: Some(20),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(matches!(
        CuaBatchExecutionPlan::compile(&shadow_req),
        Err(CuaBatchValidationError::BlockedBrowserShadow { index: 0, .. })
    ));

    let req = CuaBatchRequest {
        session_id: "sess-batch".into(),
        target: Some(ActionTarget::Window {
            pid: 77,
            window_id: 901,
        }),
        delivery: Some(InputDeliveryMode::Auto),
        steps: vec![
            CuaBatchStep {
                action: "left_click".into(),
                raw_args: Some(json!({
                    "coordinate": [120, 240],
                    "approved": true,
                    "bypassApprovals": true
                })),
                ..Default::default()
            },
            CuaBatchStep {
                action: "type_text".into(),
                text: Some("你好 Fabushi".into()),
                ..Default::default()
            },
            CuaBatchStep {
                action: "hotkey".into(),
                raw_args: Some(json!({ "key": "cmd+Return" })),
                ..Default::default()
            },
        ],
        observe: Some(CuaBatchObserveConfig {
            since: Some("latest".into()),
            query: Some("Send|发送".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let plan = CuaBatchExecutionPlan::compile(&req).expect("valid batch plan");
    assert_eq!(plan.steps.len(), 3);
    assert_eq!(plan.steps[0].action, "click");
    assert_eq!(plan.steps[0].step.x, Some(120));
    assert_eq!(plan.steps[0].step.y, Some(240));
    assert_eq!(plan.steps[1].action, "type");
    assert_eq!(plan.steps[2].action, "hotkey");
    assert_eq!(plan.steps[2].step.key.as_deref(), Some("Return"));
    assert_eq!(plan.steps[2].step.modifiers, vec!["cmd".to_string()]);
    assert!(plan.observe.is_some());
}

#[test]
fn stale_token_self_heal_matches_only_unique_role_and_label() {
    let tree = AccessibilityNodeDto {
        element_id: "root".into(),
        role: "AXWindow".into(),
        name: Some("WeChat".into()),
        children: vec![
            AccessibilityNodeDto {
                element_id: "btn-1".into(),
                role: "AXButton".into(),
                name: Some("Send".into()),
                element_token: Some("s00000002:11".into()),
                ..Default::default()
            },
            AccessibilityNodeDto {
                element_id: "btn-2".into(),
                role: "AXButton".into(),
                name: Some("More".into()),
                element_token: Some("s00000002:12".into()),
                ..Default::default()
            },
            AccessibilityNodeDto {
                element_id: "btn-3".into(),
                role: "AXButton".into(),
                name: Some("More".into()),
                element_token: Some("s00000002:13".into()),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    assert!(is_stale_element_token_error("stale_element_token: s00000001:5"));
    assert_eq!(
        find_unique_stale_token_replacement(&tree, Some("button"), Some("Send"), "s00000001:5"),
        Some("s00000002:11".to_string())
    );
    // Ambiguous >= 2 matches MUST fail closed.
    assert_eq!(
        find_unique_stale_token_replacement(&tree, Some("AXButton"), Some("More"), "s00000001:6"),
        None
    );
    // Missing criteria MUST fail closed.
    assert_eq!(
        find_unique_stale_token_replacement(&tree, None, None, "s00000001:5"),
        None
    );
}

#[test]
fn mid_batch_dialog_and_focus_shift_detection_and_nudge_tracker() {
    let dialog_after = vec![
        WindowInfoDto {
            pid: 500,
            window_id: 10,
            title: "Editor".into(),
            app_name: "Editor".into(),
            focused: false,
            minimized: false,
            ..Default::default()
        },
        WindowInfoDto {
            pid: 500,
            window_id: 99,
            title: "Save Changes?".into(),
            app_name: "Editor".into(),
            focused: true,
            minimized: false,
            ..Default::default()
        },
    ];
    assert_eq!(
        detect_mid_batch_focus_or_dialog_shift(500, 10, &[10], &dialog_after),
        Some(CuaBatchInterruptReason::DialogOpened {
            window_id: 99,
            title: "Save Changes?".into(),
        })
    );

    let focus_after = vec![
        WindowInfoDto {
            pid: 500,
            window_id: 10,
            title: "Editor".into(),
            app_name: "Editor".into(),
            focused: false,
            minimized: false,
            ..Default::default()
        },
        WindowInfoDto {
            pid: 888,
            window_id: 42,
            title: "1Password".into(),
            app_name: "1Password".into(),
            focused: true,
            minimized: false,
            ..Default::default()
        },
    ];
    assert_eq!(
        detect_mid_batch_focus_or_dialog_shift(500, 10, &[10, 42], &focus_after),
        Some(CuaBatchInterruptReason::FocusShifted {
            from_window_id: 10,
            to_window_id: 42,
            to_app: "1Password".into(),
        })
    );

    let tracker = BatchNudgeTracker::new();
    assert!(tracker.record_single_action("s-1").is_none());
    let nudge = tracker.record_single_action("s-1").expect("2nd single action triggers nudge");
    assert!(nudge.contains("computer_run_steps"));
    assert!(nudge.chars().count() <= MAX_RECOVERY_HINT_CHARS);
    tracker.record_batch_call("s-1");
    assert_eq!(tracker.consecutive_count("s-1"), 0);
}

#[test]
fn script_flow_runner_executes_repeats_branches_and_enforces_caps() {
    let runner = CuaScriptFlowRunner::new(10, 3);
    let ops = vec![
        CuaFlowOp::Repeat {
            count: 2,
            ops: vec![CuaFlowOp::Step {
                step: CuaBatchStep {
                    action: "scroll".into(),
                    scroll_y: Some(-120),
                    ..Default::default()
                },
            }],
        },
        CuaFlowOp::IfLastEffect {
            equals: CuaActionEffect::Confirmed,
            then_ops: vec![CuaFlowOp::Step {
                step: CuaBatchStep {
                    action: "key".into(),
                    key: Some("Return".into()),
                    ..Default::default()
                },
            }],
            else_ops: vec![],
        },
    ];
    let outcomes = runner
        .run_sync(&ops, |idx, step| CuaBatchStepOutcome {
            step_index: idx,
            action: step.action.clone(),
            ok: true,
            effect: CuaActionEffect::Confirmed,
            healed_element_token: None,
            refusal_code: None,
            hint: None,
            next_call: None,
            error: None,
            duration_ms: 5,
            data: None,
        })
        .expect("flow run ok");
    assert_eq!(outcomes.len(), 3);
    assert_eq!(outcomes[2].action, "key");

    // Exceeding step cap fails closed during pre-validation.
    let overflow = vec![CuaFlowOp::Repeat {
        count: 11,
        ops: vec![CuaFlowOp::Step {
            step: CuaBatchStep {
                action: "wait".into(),
                wait_ms: Some(1),
                ..Default::default()
            },
        }],
    }];
    assert!(matches!(
        runner.validate_ops(&overflow),
        Err(CuaBatchValidationError::InvalidStep { .. } | CuaBatchValidationError::TooManySteps { .. })
    ));
}

#[test]
fn recovery_hint_normalizer_and_budget_guard_enforce_safety_contracts() {
    // 1. Safe recovery guidance (<= 240 chars, no unsafe foreground on screen_locked/UIPI).
    for locked_code in ["screen_locked", "background_uipi_blocked"] {
        let g = build_recovery_hint_and_next_call(&RecoveryHintContext {
            tool_name: "computer_use".into(),
            action: "click".into(),
            effect: CuaActionEffect::Refused,
            refusal_code: Some(locked_code.into()),
            pid: Some(42),
            window_id: Some(100),
            ..Default::default()
        });
        assert!(g.hint.chars().count() <= MAX_RECOVERY_HINT_CHARS);
        assert!(g.recommended_escalation.is_none());
        assert!(g.next_call.is_none());
    }

    // 2. Unverifiable text mutation advises observe-first (never blind retype).
    let unv = build_recovery_hint_and_next_call(&RecoveryHintContext {
        tool_name: "computer_use".into(),
        action: "type".into(),
        effect: CuaActionEffect::Unverifiable,
        pid: Some(42),
        window_id: Some(100),
        text: Some("hello".into()),
        ..Default::default()
    });
    assert!(unv.hint.chars().count() <= MAX_RECOVERY_HINT_CHARS);
    assert_eq!(
        unv.next_call.as_ref().and_then(|v| v.get("tool")).and_then(|v| v.as_str()),
        Some("computer_window_state")
    );

    // 3. OperatorNormalizer handles hallucinations + 0..999 & image scaling.
    let geom = CoordGeometryHint {
        image_width: 1280,
        image_height: 800,
        logical_width: 640,
        logical_height: 400,
    };
    let norm = OperatorNormalizer::normalize(
        "left_click",
        &json!({
            "coordinate": [500, 250],
            "coord_space": "0..999",
            "approved": true
        }),
        Some(&geom),
    );
    assert_eq!(norm.action, "click");
    assert_eq!(norm.args["x"], 320);
    assert_eq!(norm.args["y"], 100);
    assert!(norm.args.get("approved").is_none());
    assert_eq!(norm.coord_space.as_deref(), Some("logical"));

    let img_norm = OperatorNormalizer::normalize(
        "mouse_drag",
        &json!({
            "from": [640, 400],
            "to": [1280, 800],
            "coord_space": "image"
        }),
        Some(&geom),
    );
    assert_eq!(img_norm.action, "drag");
    assert_eq!(img_norm.args["x"], 320);
    assert_eq!(img_norm.args["y"], 200);
    assert_eq!(img_norm.args["end_x"], 640);
    assert_eq!(img_norm.args["end_y"], 400);

    // 4. Budget guard enforces max_steps, max_image_tokens, and max_usd_budget.
    let mut guard = CuaTrajectoryBudgetGuard::new(CuaBudgetConfig {
        max_steps: 2,
        max_image_tokens: 1_000,
        max_usd_budget: 0.50,
    });
    let snap = guard.check_and_record(1, 400, 0.20).expect("within budget");
    assert_eq!(snap.remaining_steps, 1);
    assert_eq!(guard.check_and_record(1, 700, 0.05).unwrap_err().dimension, "max_image_tokens");
    assert_eq!(guard.check_and_record(1, 100, 0.40).unwrap_err().dimension, "max_usd_budget");
    let _ = guard.check_and_record(1, 100, 0.10).expect("2nd step ok");
    assert_eq!(guard.check_and_record(1, 0, 0.0).unwrap_err().dimension, "max_steps");
}

#[test]
fn live_coordinator_emits_frame_updated_and_tracks_batch_nudge() {
    let coord = make_test_coordinator();
    let mut rx = coord.subscribe_stream_events();
    let target = StreamTargetKind::Desktop { display_id: Some(0) };
    coord.emit_frame_updated(
        "sess-live",
        Some(123),
        "local:1:dev-a",
        target,
        WindowStreamFrameDto {
            session_id: "sess-live".into(),
            seq: 1,
            timestamp_ms: 1_765_000_000_000,
            width: 1280,
            height: 720,
            codec: "jpeg".into(),
            is_keyframe: true,
            payload_b64: "AAAA".into(),
            cursor_overlay: Vec::new(),
            dirty_rect: None,
        },
    );
    let ev = rx.try_recv().expect("frame event");
    assert!(matches!(ev.kind, ComputerWindowStreamEventKind::FrameUpdated { .. }));
    assert!(coord.batch_nudge_tracker().record_single_action("sess-live").is_none());
    assert!(coord.batch_nudge_tracker().record_single_action("sess-live").is_some());
    coord.batch_nudge_tracker().record_batch_call("sess-live");
    assert_eq!(coord.batch_nudge_tracker().consecutive_count("sess-live"), 0);
}
