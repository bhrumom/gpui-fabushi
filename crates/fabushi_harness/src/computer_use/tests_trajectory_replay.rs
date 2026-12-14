//! Regression tests for TrajectoryStore scope frame caching, data URL prefix stripping,
//! and LiveComputerUseCoordinator before/after thumbnail hydration.

use std::sync::Arc;

use gpui_telegram_proto::computer_contracts::{InputDeliveryMode, TrajectoryStepDto};
use gpui_telegram_proto::remote_control_contracts::{StreamTargetKind, WindowStreamFrameDto};

use super::*;
use crate::security::approval::ApprovalLedger;

fn make_test_coordinator() -> LiveComputerUseCoordinator {
    let ledger = Arc::new(ApprovalLedger::new());
    let gate = Arc::new(
        ComputerUsePolicyGate::new(ComputerUsePermissionMode::Standard, ledger).expect("gate"),
    );
    let caps = LiveComputerUseCoordinator::build_host_capabilities(
        true,
        true,
        true,
        true,
        SidecarAvailability::Unavailable {
            reason: "test".to_string(),
            install_hint: "none".to_string(),
        },
    );
    LiveComputerUseCoordinator::new(gate, caps, CuaDriverSidecarConfig::default())
}

#[test]
fn coordinator_emit_frame_updated_hydrates_before_and_backfills_after_trajectory_frames() {
    let coord = make_test_coordinator();
    let chat_id = Some(4242);
    let node_id = "local:mac-test";
    let target = StreamTargetKind::Window {
        pid: 700,
        window_id: 20683,
        app_name: "QuickTime Player".to_string(),
        title: "Window #20683".to_string(),
    };

    // 1. A live frame arrives before step 1 -> cached as scope frame with data URL prefix stripped.
    coord.emit_frame_updated(
        "sess-replay-1",
        chat_id,
        node_id,
        target.clone(),
        WindowStreamFrameDto {
            session_id: "sess-replay-1".to_string(),
            seq: 1,
            width: 320,
            height: 200,
            codec: "jpeg".to_string(),
            payload_b64: "data:image/jpeg;base64,RkVCRUZPUkU=".to_string(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            is_keyframe: true,
            dirty_rect: None,
            cursor_overlay: Vec::new(),
        },
    );

    // 2. Step 1 is recorded with NO before_frame_b64 and NO after_frame_b64 ->
    //    before_frame_b64 auto-hydrates from the cached scope frame!
    let (_tid1, s1) = coord.record_trajectory_step_for_scope(
        chat_id,
        node_id,
        "QuickTime Click",
        TrajectoryStepDto {
            action_name: "click".to_string(),
            target_summary: "Play button".to_string(),
            cursor_x: Some(160),
            cursor_y: Some(100),
            delivery_mode: InputDeliveryMode::Background,
            before_frame_b64: None,
            after_frame_b64: None,
            verify_passed: Some(true),
            verify_summary: Some("ok".to_string()),
            duration_ms: 120,
            ..TrajectoryStepDto::default()
        },
    );
    assert_eq!(s1.before_frame_b64.as_deref(), Some("RkVCRUZPUkU="));
    assert!(s1.after_frame_b64.is_none());

    // 3. A post-action live frame arrives right after step 1 -> backfills step 1's missing after_frame_b64!
    coord.emit_frame_updated(
        "sess-replay-1",
        chat_id,
        node_id,
        target,
        WindowStreamFrameDto {
            session_id: "sess-replay-1".to_string(),
            seq: 2,
            width: 320,
            height: 200,
            codec: "png".to_string(),
            payload_b64: "data:image/png;base64,RkVBRlRFUg==".to_string(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            is_keyframe: true,
            dirty_rect: None,
            cursor_overlay: Vec::new(),
        },
    );

    // 4. Step 2 records a data-URL after_frame_b64 and leaves before_frame_b64 None ->
    //    before_frame_b64 hydrates from step 1's post-frame, and step 2's after_frame_b64 strips prefix!
    let (_tid2, s2) = coord.record_trajectory_step_for_scope(
        chat_id,
        node_id,
        "QuickTime Click",
        TrajectoryStepDto {
            action_name: "type".to_string(),
            target_summary: "Search box".to_string(),
            delivery_mode: InputDeliveryMode::Background,
            before_frame_b64: None,
            after_frame_b64: Some("data:image/png;base64,U1RFUDJBRlRFUg==".to_string()),
            verify_passed: Some(true),
            duration_ms: 85,
            ..TrajectoryStepDto::default()
        },
    );
    assert_eq!(s2.before_frame_b64.as_deref(), Some("RkVBRlRFUg=="));
    assert_eq!(s2.after_frame_b64.as_deref(), Some("U1RFUDJBRlRFUg=="));

    let trajs = coord.list_chat_trajectories(4242);
    assert_eq!(trajs.len(), 1);
    assert_eq!(trajs[0].steps.len(), 2);
    assert_eq!(
        trajs[0].steps[0].after_frame_b64.as_deref(),
        Some("RkVBRlRFUg=="),
        "live frame arriving after step 1 must backfill step 1's after_frame_b64"
    );
    assert_eq!(
        trajs[0].steps[1].before_frame_b64.as_deref(),
        Some("RkVBRlRFUg==")
    );
    assert_eq!(
        trajs[0].steps[1].after_frame_b64.as_deref(),
        Some("U1RFUDJBRlRFUg==")
    );
}
