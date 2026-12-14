use fabushi_remote_engine::accessibility::reset_headless_fixture_state;
use fabushi_remote_engine::capabilities::probe_host_capabilities;
use fabushi_remote_engine::capture::window_stream::{
    BoundedFrameRing, MAX_STREAM_FPS, MAX_STREAM_MAX_DIMENSION, MIN_STREAM_FPS,
    MIN_STREAM_MAX_DIMENSION, WindowStreamCodec, WindowStreamConfig, WindowStreamHub,
    probe_window_stream_capabilities,
};
use fabushi_remote_engine::capture::{
    CaptureFormat, CapturedFrame, HeadlessMockCaptureBackend, ScreenCaptureBackend,
    ScreenCaptureEngine,
};
use fabushi_remote_engine::control_lease::{
    LOCAL_HUMAN_TAKEOVER_CONTROLLER_PREFIX, RemoteControlHub, is_local_in_process_session,
};
use fabushi_remote_engine::cua_runtime::{
    FabushiCuaRuntime, HumanTakeoverInputKind, HumanTakeoverInputRequest, TargetedActionRequest,
    WindowStateRequest,
};
use fabushi_remote_engine::cursor_overlay::{
    CursorOverlayBackend, CursorOverlayCapabilities, CursorOverlayRenderCommand,
    NativeCursorOverlayManager, OVERLAY_BITMAP_SIZE, action_triggers_click_ripple, argb_to_rgb,
    parse_session_color_argb, probe_cursor_overlay_capabilities, rasterize_cursor_overlay_bgra,
};
use fabushi_remote_engine::error::{EngineResult, RemoteEngineError};
use fabushi_remote_engine::grounding::{
    GroundingOptions, GroundingSource, OcrBackendKind, OcrCapabilities, OcrProvider, OcrTextSpan,
    VisualGrounder, ZoomCropRequest, crop_and_zoom_rgba, crop_local_to_window_coords,
    probe_ocr_capabilities,
};
use fabushi_remote_engine::input::macos_ascii_char_keycode;
use fabushi_remote_engine::presence::CursorPresenceHub;
use fabushi_remote_engine::set_headless_test_mode;
use fabushi_remote_engine::trajectory::{
    FfmpegRenderOptions, RecordStepInput, TrajectoryRecorder, TrajectoryRecorderConfig,
    build_ffmpeg_concat_manifest, build_ffmpeg_trajectory_args, encode_bounded_thumbnail_b64,
    probe_ffmpeg_availability,
};
use fabushi_remote_engine::verify_state::VerifyStateRequest;
use gpui_telegram_proto::{
    AccessibilityNodeDto, ActionTarget, AgentCursorPresenceDto, CuaTrajectoryDto, DisplayInfoDto,
    InputDeliveryMode, NativeCursorOverlayConfigDto, NativeCursorOverlayStyle, PredicateEvalDto,
    RemoteControlMode, RemoteControllerKind, RemoteSessionDto, StatePredicateDto,
    StatePredicateKind, StreamTargetKind, TrajectoryStepDto, VerifyOutcome, VerifyStateResultDto,
    WindowStateSnapshotDto,
};
use image::{Rgba, RgbaImage};
use parking_lot::Mutex;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn init_headless() {
    set_headless_test_mode(true);
}

fn make_agent_session(session_id: &str) -> RemoteSessionDto {
    RemoteSessionDto {
        session_id: session_id.to_string(),
        controller_kind: RemoteControllerKind::AiMcp,
        controller_name: "Fabushi CUA 2.0 Agent".to_string(),
        controller_platform: "test".to_string(),
        controller_id: "agent-cua-2".to_string(),
        target_node_id: "local-node".to_string(),
        target_device_id: "local-dev".to_string(),
        mode: RemoteControlMode::AiControl,
        ..Default::default()
    }
}

struct PermissionDeniedCaptureBackend;

impl ScreenCaptureBackend for PermissionDeniedCaptureBackend {
    fn list_displays(&self) -> EngineResult<Vec<DisplayInfoDto>> {
        Ok(vec![])
    }

    fn capture_display(&self, _idx: u32, _fmt: CaptureFormat) -> EngineResult<CapturedFrame> {
        Err(RemoteEngineError::PermissionDenied(
            "Screen Recording permission denied".to_string(),
        ))
    }

    fn capture_rgba(&self, _idx: u32) -> EngineResult<Option<RgbaImage>> {
        Err(RemoteEngineError::PermissionDenied(
            "Screen Recording permission denied".to_string(),
        ))
    }

    fn capture_window_rgba(&self, _window_id: u64) -> EngineResult<Option<RgbaImage>> {
        Err(RemoteEngineError::PermissionDenied(
            "Screen Recording permission denied".to_string(),
        ))
    }
}

struct SpyOverlayBackend {
    commands: Mutex<Vec<CursorOverlayRenderCommand>>,
    hide_count: AtomicUsize,
}

impl SpyOverlayBackend {
    fn new() -> Self {
        Self {
            commands: Mutex::new(Vec::new()),
            hide_count: AtomicUsize::new(0),
        }
    }

    fn commands(&self) -> Vec<CursorOverlayRenderCommand> {
        self.commands.lock().clone()
    }

    fn hides(&self) -> usize {
        self.hide_count.load(Ordering::SeqCst)
    }
}

impl CursorOverlayBackend for SpyOverlayBackend {
    fn capabilities(&self) -> CursorOverlayCapabilities {
        CursorOverlayCapabilities {
            supported: true,
            backend: Some("spy_test_overlay".to_string()),
            click_through_guaranteed: true,
            limitation: None,
        }
    }

    fn render(&self, cmd: &CursorOverlayRenderCommand) -> EngineResult<bool> {
        self.commands.lock().push(cmd.clone());
        Ok(true)
    }

    fn hide(&self) {
        self.hide_count.fetch_add(1, Ordering::SeqCst);
    }
}

struct MockOcrProvider {
    spans: Vec<OcrTextSpan>,
}

impl OcrProvider for MockOcrProvider {
    fn capabilities(&self) -> OcrCapabilities {
        OcrCapabilities {
            supported: true,
            backend: OcrBackendKind::Custom,
            backend_name: "mock_ocr_test".to_string(),
            languages: vec!["en-US".to_string()],
            limitation: None,
        }
    }

    fn recognize_rgba(&self, _image: &RgbaImage) -> EngineResult<Vec<OcrTextSpan>> {
        Ok(self.spans.clone())
    }
}

#[test]
fn window_stream_single_window_desktop_ring_dedup_clamping_and_fail_closed() {
    init_headless();
    let mock_backend = Arc::new(HeadlessMockCaptureBackend::default());
    let capture = Arc::new(ScreenCaptureEngine::with_backend(mock_backend.clone()));
    let presence = Arc::new(CursorPresenceHub::new());
    let hub = WindowStreamHub::new(capture, Arc::clone(&presence));

    let caps = probe_window_stream_capabilities();
    assert!(caps.single_window_streaming_supported);
    assert!(caps.desktop_streaming_supported);
    assert_eq!(caps.max_fps, MAX_STREAM_FPS);

    // Register an AI cursor so stream frames include cursor overlay metadata.
    presence
        .update(AgentCursorPresenceDto {
            session_id: "ai-stream-1".to_string(),
            label: "Fabushi Agent".to_string(),
            x: 160,
            y: 90,
            nx: 0.5,
            ny: 0.5,
            shape: "pointer".to_string(),
            badge: Some("AI".to_string()),
            active_action: Some("click".to_string()),
            is_human: false,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
            ..Default::default()
        })
        .unwrap();

    // Verify dynamic clamping of out-of-range FPS and max_dimension.
    let mut cfg = WindowStreamConfig::for_window(4242, 9001, "Notes", "Draft");
    cfg.max_fps = 240;
    cfg.max_dimension = 10_000;
    cfg.ring_capacity = 99;
    let session = hub.open_session_with_id("win-sess-1", cfg).unwrap();
    let clamped = session.config();
    assert!(matches!(
        clamped.target,
        StreamTargetKind::Window {
            pid: 4242,
            window_id: 9001,
            ..
        }
    ));
    assert_eq!(clamped.max_fps, MAX_STREAM_FPS);
    assert_eq!(clamped.max_dimension, MAX_STREAM_MAX_DIMENSION);
    assert_eq!(clamped.ring_capacity, 8);

    let tuned = session.update_tuning(Some(0), Some(16), Some(WindowStreamCodec::Png));
    assert_eq!(tuned.max_fps, MIN_STREAM_FPS);
    assert_eq!(tuned.max_dimension, MIN_STREAM_MAX_DIMENSION);
    assert_eq!(tuned.codec, WindowStreamCodec::Png);

    // Restore JPEG codec & 1280px cap for frame tests.
    session.update_tuning(
        Some(20),
        Some(1280),
        Some(WindowStreamCodec::Jpeg { quality: 80 }),
    );

    let rx = session.subscribe_latest();
    assert!(rx.borrow().is_none());

    // First capture produces a fresh frame with attached AI cursor overlay.
    let f1 = session
        .capture_next_frame()
        .unwrap()
        .expect("first frame must be emitted");
    assert_eq!(f1.seq, 1);
    assert_eq!(f1.codec, "jpeg");
    assert!(!f1.data.is_empty());
    assert_eq!(f1.cursor_overlay.len(), 1);
    assert_eq!(f1.cursor_overlay[0].session_id, "ai-stream-1");
    assert!(rx.borrow().as_ref().is_some_and(|f| f.seq == 1));

    // Second capture without pixel mutation is deduplicated cleanly.
    let dup = session.capture_next_frame().unwrap();
    assert!(dup.is_none(), "identical frame must be deduplicated");
    assert_eq!(session.metrics().frames_deduplicated, 1);

    // Mutate framebuffer pixels -> dirty frame emitted with non-empty dirty_rect.
    mock_backend.bump_pattern();
    let f2 = session
        .capture_next_frame()
        .unwrap()
        .expect("mutated frame must be emitted");
    assert_eq!(f2.seq, 2);
    assert_ne!(f2.frame_hash, f1.frame_hash);
    let dirty = f2
        .dirty_rect
        .expect("changed pixels should report a bounding dirty_rect");
    assert!(dirty.width > 0 && dirty.height > 0);

    // Proto DTO conversion round-trips cleanly.
    let dto = f2.to_proto_dto();
    assert_eq!(dto.session_id, "win-sess-1");
    assert_eq!(dto.seq, 2);
    assert!(!dto.payload_b64.is_empty());
    assert_eq!(dto.dirty_rect, Some(dirty));
    assert_eq!(dto.cursor_overlay.len(), 1);

    // Desktop streaming also works cleanly.
    let desktop_sess = hub
        .open_session(WindowStreamConfig::for_desktop(Some(0)))
        .unwrap();
    let df1 = desktop_sess
        .capture_next_frame()
        .unwrap()
        .expect("desktop stream must emit initial frame");
    assert_eq!(df1.seq, 1);
    assert_eq!(hub.active_session_count(), 2);

    // Closing session rejects subsequent captures cleanly.
    assert!(hub.close_session("win-sess-1"));
    assert!(session.is_closed());
    assert!(matches!(
        session.capture_next_frame(),
        Err(RemoteEngineError::Unavailable(_))
    ));
    hub.close_all();
    assert_eq!(hub.active_session_count(), 0);

    // Verify bounded ring buffer latest-frame drop policy directly.
    let mut ring = BoundedFrameRing::new(3);
    assert_eq!(ring.capacity(), 3);
    for i in 1..=10u64 {
        let mut frame = (*f1).clone();
        frame.seq = i;
        ring.push(Arc::new(frame));
        assert!(ring.len() <= 3);
    }
    assert_eq!(ring.dropped_frames(), 7);
    let newest = ring.take_latest().expect("ring must yield newest frame");
    assert_eq!(newest.seq, 10);
    assert!(ring.is_empty());
    assert_eq!(ring.dropped_frames(), 9);

    // Fail-closed: PermissionDenied backend MUST return PermissionDenied (never fake gray frames!).
    let denied_hub = WindowStreamHub::new(
        Arc::new(ScreenCaptureEngine::with_backend(Arc::new(
            PermissionDeniedCaptureBackend,
        ))),
        Arc::new(CursorPresenceHub::new()),
    );
    let denied_sess = denied_hub
        .open_session(WindowStreamConfig::for_window(1, 2, "App", "Win"))
        .unwrap();
    let err = denied_sess
        .capture_next_frame()
        .expect_err("missing permission must fail closed");
    assert!(matches!(err, RemoteEngineError::PermissionDenied(_)));
}

#[test]
fn cursor_overlay_presence_auto_sync_ripple_and_rasterizer() {
    init_headless();
    let _caps = probe_cursor_overlay_capabilities();
    assert_eq!(parse_session_color_argb("#3B82F6"), 0xFF3B_82F6);
    assert_eq!(parse_session_color_argb("#10B98180"), 0x8010_B981);
    assert_eq!(parse_session_color_argb("invalid"), 0xFF3B_82F6);
    assert_eq!(argb_to_rgb(0xFF3B_82F6), (0x3B, 0x82, 0xF6));
    assert!(action_triggers_click_ripple(Some("click")));
    assert!(action_triggers_click_ripple(Some("double_click")));
    assert!(action_triggers_click_ripple(Some("press")));
    assert!(!action_triggers_click_ripple(Some("move")));
    assert!(!action_triggers_click_ripple(None));

    // Verify pure-Rust premultiplied BGRA8 cursor+halo+ripple sprite rasterizer invariants.
    let sprite = rasterize_cursor_overlay_bgra(
        (59, 130, 246),
        NativeCursorOverlayStyle::Adaptive,
        true,
        0.35,
    );
    assert_eq!(
        sprite.len(),
        (OVERLAY_BITMAP_SIZE as usize) * (OVERLAY_BITMAP_SIZE as usize) * 4
    );
    let mut visible_pixels = 0usize;
    for px in sprite.chunks_exact(4) {
        let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
        assert!(
            b <= a && g <= a && r <= a,
            "BGRA8 sprite must be strictly premultiplied for Win32 ULW_ALPHA"
        );
        if a > 0 {
            visible_pixels += 1;
        }
    }
    assert!(visible_pixels > 100, "sprite must draw visible arrow + halo + ripple");
    // Corner pixel (0, 0) must remain fully transparent.
    assert_eq!(sprite[3], 0);

    // Wire SpyOverlayBackend into NativeCursorOverlayManager and attach to CursorPresenceHub.
    let spy = Arc::new(SpyOverlayBackend::new());
    let overlay = Arc::new(NativeCursorOverlayManager::with_backend(
        NativeCursorOverlayConfigDto::default(),
        spy.clone(),
    ));
    let presence = CursorPresenceHub::new();
    presence.attach_overlay(Arc::clone(&overlay));

    // Invalid hex color is rejected cleanly.
    let bad_cfg = NativeCursorOverlayConfigDto {
        session_color_hex: "not-a-color".to_string(),
        ..Default::default()
    };
    assert!(matches!(
        overlay.set_config(bad_cfg),
        Err(RemoteEngineError::InvalidArgument(_))
    ));

    let t0 = 5_000_000i64;
    // Human cursor MUST NOT render the virtual Agent overlay.
    presence
        .update_at(
            AgentCursorPresenceDto {
                session_id: "human-1".to_string(),
                label: "Owner".to_string(),
                x: 200,
                y: 300,
                nx: 0.2,
                ny: 0.3,
                is_human: true,
                updated_at_ms: t0,
                ..Default::default()
            },
            t0,
        )
        .unwrap();
    assert!(spy.commands().is_empty());
    assert!(!overlay.state_snapshot().visible);

    // Agent move action updates overlay WITHOUT ripple.
    presence
        .update_at(
            AgentCursorPresenceDto {
                session_id: "ai-1".to_string(),
                label: "Coder".to_string(),
                x: 420,
                y: 260,
                nx: 0.4,
                ny: 0.4,
                active_action: Some("move".to_string()),
                is_human: false,
                updated_at_ms: t0 + 100,
                ..Default::default()
            },
            t0 + 100,
        )
        .unwrap();
    assert_eq!(spy.commands().len(), 1);
    assert!(!spy.commands()[0].trigger_ripple);
    let st1 = overlay.state_snapshot();
    assert!(st1.visible);
    assert!(st1.native_rendered);
    assert_eq!((st1.x, st1.y), (420, 260));
    assert_eq!(st1.ripple_count, 0);

    // Agent click action triggers click ripple.
    presence
        .update_at(
            AgentCursorPresenceDto {
                session_id: "ai-1".to_string(),
                label: "Coder".to_string(),
                x: 420,
                y: 260,
                nx: 0.4,
                ny: 0.4,
                active_action: Some("click".to_string()),
                is_human: false,
                updated_at_ms: t0 + 200,
                ..Default::default()
            },
            t0 + 200,
        )
        .unwrap();
    assert_eq!(spy.commands().len(), 2);
    assert!(spy.commands()[1].trigger_ripple);
    assert_eq!(overlay.state_snapshot().ripple_count, 1);

    // Expiring the AI cursor via TTL hides the native overlay automatically.
    let pruned = presence.prune_expired_at(t0 + 20_000);
    assert_eq!(pruned, 1);
    assert!(!overlay.state_snapshot().visible);
    assert!(spy.hides() >= 1);

    // Disabling overlay in config hides it and suppresses further renders.
    overlay.set_enabled(false);
    presence
        .update_at(
            AgentCursorPresenceDto {
                session_id: "ai-2".to_string(),
                label: "Agent 2".to_string(),
                x: 100,
                y: 100,
                active_action: Some("click".to_string()),
                is_human: false,
                updated_at_ms: t0 + 21_000,
                ..Default::default()
            },
            t0 + 21_000,
        )
        .unwrap();
    assert_eq!(spy.commands().len(), 2);
}

#[test]
fn visual_grounding_ax_som_ocr_fusion_and_zoom_crop() {
    init_headless();
    let default_ocr_caps = probe_ocr_capabilities();
    assert!(!default_ocr_caps.supported);

    let snapshot = WindowStateSnapshotDto {
        snapshot_id: "s00000001".to_string(),
        frame_id: 42,
        session_id: "sess-g".to_string(),
        pid: 1001,
        window_id: 100_101,
        title: "Fabushi Editor".to_string(),
        bounds: [100, 50, 800, 600],
        scale_factor_x100: 100,
        logical_width: 800,
        logical_height: 600,
        focused: true,
        minimized: false,
        tree: Some(AccessibilityNodeDto {
            element_id: "root".to_string(),
            role: "AXWindow".to_string(),
            name: Some("Fabushi Editor".to_string()),
            bounds: Some([100, 50, 800, 600]),
            element_token: Some("s00000001:0".to_string()),
            children: vec![
                AccessibilityNodeDto {
                    element_id: "btn-save".to_string(),
                    role: "AXButton".to_string(),
                    name: Some("Save".to_string()),
                    bounds: Some([120, 70, 100, 36]), // window-local: [20, 20, 100, 36]
                    actions: vec!["press".to_string()],
                    element_token: Some("s00000001:1".to_string()),
                    ..Default::default()
                },
                AccessibilityNodeDto {
                    element_id: "btn-unlabeled".to_string(),
                    role: "AXButton".to_string(),
                    name: None,
                    bounds: Some([260, 70, 120, 36]), // window-local: [160, 20, 120, 36]
                    actions: vec!["press".to_string()],
                    element_token: Some("s00000001:2".to_string()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        frame_data_url: None,
        captured_at_ms: 1_765_000_000_000,
        ..WindowStateSnapshotDto::default()
    };

    let mock_ocr = Arc::new(MockOcrProvider {
        spans: vec![
            // Overlaps unlabeled AXButton -> enriches AX mark into AxAndOcr with label "Deploy".
            OcrTextSpan {
                text: "Deploy".to_string(),
                confidence: 0.96,
                bounds: [170, 24, 90, 26],
            },
            // Pure canvas text with no AX node -> becomes standalone Ocr mark.
            OcrTextSpan {
                text: "Run Pipeline".to_string(),
                confidence: 0.91,
                bounds: [320, 220, 140, 32],
            },
        ],
    });
    let grounder = VisualGrounder::with_ocr_provider(mock_ocr);
    let img = RgbaImage::from_pixel(800, 600, Rgba([24, 28, 36, 255]));

    let view1 = grounder
        .ground_window(&snapshot, Some(&img), &GroundingOptions::default())
        .unwrap();
    let view2 = grounder
        .ground_window(&snapshot, Some(&img), &GroundingOptions::default())
        .unwrap();
    assert_eq!(view1.marks, view2.marks, "SoM indices must be deterministic");
    assert!(view1.ocr_used);
    assert_eq!(view1.marks.len(), 3);

    // Row-major order: Save (x=20,y=20) -> Deploy (x=160,y=20) -> Run Pipeline (x=320,y=220).
    assert_eq!(view1.marks[0].mark_id, 1);
    assert_eq!(view1.marks[0].source, GroundingSource::Ax);
    assert_eq!(view1.marks[0].label, "Save");
    assert_eq!(view1.marks[0].element_token.as_deref(), Some("s00000001:1"));

    assert_eq!(view1.marks[1].mark_id, 2);
    assert_eq!(view1.marks[1].source, GroundingSource::AxAndOcr);
    assert_eq!(view1.marks[1].label, "Deploy");
    assert_eq!(view1.marks[1].element_token.as_deref(), Some("s00000001:2"));

    assert_eq!(view1.marks[2].mark_id, 3);
    assert_eq!(view1.marks[2].source, GroundingSource::Ocr);
    assert_eq!(view1.marks[2].label, "Run Pipeline");
    assert!(view1.marks[2].element_token.is_none());

    assert!(
        view1
            .annotated_frame_data_url
            .as_deref()
            .is_some_and(|u| u.starts_with("data:image/jpeg;base64,"))
    );
    let legend = view1.format_legend();
    assert!(legend.contains("[#1] AXButton \"Save\" token=s00000001:1"));
    assert!(legend.contains("[#2] AXButton \"Deploy\" token=s00000001:2"));
    assert!(legend.contains("[#3] OcrText \"Run Pipeline\""));

    // Precision crop_bounds + 2x zoom projects marks and round-trips coordinates cleanly.
    let cropped = crop_and_zoom_rgba(
        &img,
        Some([0, 0, 800, 600]),
        &ZoomCropRequest {
            crop_bounds: [300, 200, 200, 100],
            zoom_factor: 2.0,
            max_dimension: Some(1280),
            annotate_marks: true,
        },
        &view1.marks,
    )
    .unwrap();
    assert_eq!(cropped.output_width, 400);
    assert_eq!(cropped.output_height, 200);
    assert_eq!(cropped.marks_in_crop.len(), 1);
    assert_eq!(cropped.marks_in_crop[0].mark_id, 3);
    let crop_center = cropped.marks_in_crop[0].center;
    let (mapped_x, mapped_y) = crop_local_to_window_coords(
        cropped.crop_bounds,
        cropped.output_width,
        cropped.output_height,
        crop_center[0],
        crop_center[1],
    );
    assert!((mapped_x - view1.marks[2].center[0]).abs() <= 1);
    assert!((mapped_y - view1.marks[2].center[1]).abs() <= 1);
}

#[test]
fn trajectory_recorder_bounded_ring_thumbnails_json_and_ffmpeg_args() {
    init_headless();
    let recorder = TrajectoryRecorder::with_config(TrajectoryRecorderConfig {
        max_trajectories: 3,
        max_steps_per_trajectory: 4,
        thumbnail_max_dim: 240,
        thumbnail_max_bytes: 32 * 1024,
        capture_thumbnails: true,
    });

    // Bounded max_trajectories eviction: creating 5 keeps strictly the latest 3.
    for idx in 1..=5u32 {
        recorder
            .start_trajectory(
                format!("traj-{idx}"),
                Some(u64::from(idx)),
                "node-1",
                format!("Run #{idx}"),
            )
            .unwrap();
    }
    assert_eq!(recorder.trajectory_count(), 3);
    assert!(recorder.get_trajectory("traj-1").is_none());
    assert!(recorder.get_trajectory("traj-2").is_none());
    assert!(recorder.get_trajectory("traj-5").is_some());

    // Capture a real JPEG frame for bounded thumbnail encoding test.
    let engine = ScreenCaptureEngine::headless();
    let sample_frame = engine
        .capture_screen(0, CaptureFormat::Jpeg { quality: 85 })
        .unwrap();
    let thumb = encode_bounded_thumbnail_b64(&sample_frame, 240, 32 * 1024)
        .expect("thumbnail must encode cleanly");
    assert!(thumb.len() <= (32 * 1024 * 4) / 3 + 16);

    // Bounded max_steps_per_trajectory ring: recording 10 steps retains strictly steps 6..=9.
    for step_i in 0..10u32 {
        recorder
            .record_step(
                "traj-5",
                RecordStepInput {
                    timestamp_ms: Some(1_765_000_000_000 + i64::from(step_i) * 500),
                    action_name: "click".to_string(),
                    target_summary: format!("button-{step_i}"),
                    cursor_x: Some(120 + (step_i as i32) * 10),
                    cursor_y: Some(240 + (step_i as i32) * 5),
                    delivery_mode: InputDeliveryMode::Background,
                    before_frame: Some(sample_frame.clone()),
                    after_frame: Some(sample_frame.clone()),
                    duration_ms: 42,
                    ..Default::default()
                },
            )
            .unwrap();
    }

    // Attach tri-state verify outcome onto latest step.
    assert!(recorder.attach_verify_result(
        "traj-5",
        None,
        &VerifyStateResultDto {
            outcome: VerifyOutcome::Satisfied,
            stable_samples_observed: 2,
            elapsed_ms: 85,
            predicates: vec![PredicateEvalDto {
                index: 0,
                kind: StatePredicateKind::ElementValueEquals,
                outcome: VerifyOutcome::Satisfied,
                reason: None,
            }],
            frame_data_url: None,
        },
    ));

    let finished = recorder.finish_trajectory("traj-5").unwrap();
    assert!(finished.ended_at_ms.is_some());
    assert_eq!(finished.steps.len(), 4);
    let indices: Vec<u32> = finished.steps.iter().map(|s| s.step_index).collect();
    assert_eq!(indices, vec![6, 7, 8, 9]);
    let last = finished.steps.last().unwrap();
    assert_eq!(last.verify_passed, Some(true));
    assert!(last.before_frame_b64.is_some());
    assert!(last.after_frame_b64.is_some());

    // JSON timeline export round-trips cleanly to CuaTrajectoryDto.
    let json = recorder.export_timeline_json("traj-5").unwrap();
    let parsed: CuaTrajectoryDto = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, finished);

    // Honest ffmpeg probe + shell-free argv builder (action zoom + idle fast-forward).
    let ff = probe_ffmpeg_availability();
    assert_eq!(ff.available, finished.ffmpeg_render_available);

    let opts = FfmpegRenderOptions {
        fps: 24,
        output_width: 1281, // odd dimension auto-clamped to even 1280 for yuv420p
        output_height: 721,
        action_zoom: true,
        action_zoom_factor: 1.4,
        idle_fast_forward: true,
        idle_speed_multiplier: 4.0,
        max_idle_gap_ms: 1_000,
        crf: 22,
    };
    let args = build_ffmpeg_trajectory_args(
        Path::new("/tmp/trajectory_concat.txt"),
        Path::new("/tmp/trajectory_replay.mp4"),
        &finished.steps,
        &opts,
    )
    .unwrap();
    assert!(args.iter().any(|a| a == "concat"));
    assert!(args.iter().any(|a| a == "libx264"));
    assert!(args.iter().any(|a| a == "+faststart"));
    let vf_idx = args.iter().position(|a| a == "-vf").expect("-vf flag missing");
    let vf = &args[vf_idx + 1];
    assert!(vf.contains("scale=1280:720"));
    assert!(vf.contains("zoompan="));
    assert!(vf.contains("setpts=PTS/4.00"));

    // Reject control characters / NUL in paths.
    assert!(
        build_ffmpeg_trajectory_args(
            Path::new("/tmp/bad\npath.txt"),
            Path::new("/tmp/out.mp4"),
            &[] as &[TrajectoryStepDto],
            &opts,
        )
        .is_err()
    );

    // Concat manifest compresses idle gaps > max_idle_gap_ms.
    let manifest = build_ffmpeg_concat_manifest(
        &[
            (std::path::PathBuf::from("/tmp/frame_0.jpg"), 500),
            (std::path::PathBuf::from("/tmp/frame_1.jpg"), 5_000),
        ],
        &opts,
    )
    .unwrap();
    assert!(manifest.starts_with("ffconcat version 1.0\n"));
    assert!(manifest.contains("duration 0.500\n"));
    // 1000ms + (4000ms / 4.0) = 2000ms = 2.000s
    assert!(manifest.contains("duration 2.000\n"));
}

#[tokio::test]
async fn cua_runtime_wires_overlay_grounding_and_trajectory_end_to_end() {
    init_headless();
    reset_headless_fixture_state();

    let runtime = FabushiCuaRuntime::headless();
    runtime.trajectory().set_capture_thumbnails(true);
    let caps = probe_host_capabilities("2.38.0");
    assert!(caps.features.contains_key("window_stream"));
    assert!(caps.features.contains_key("cursor_overlay"));
    assert!(caps.features.contains_key("visual_grounding"));
    assert!(caps.features.contains_key("trajectory_ffmpeg"));

    let windows = runtime.list_windows(None).unwrap();
    let target = &windows[0];
    let sess = make_agent_session("cua-e2e-1");
    let _ = runtime.control_hub().register_session(sess);

    // Ground window state via FabushiCuaRuntime::ground_window_state.
    let grounded = runtime
        .ground_window_state(
            &WindowStateRequest {
                session_id: "cua-e2e-1".to_string(),
                pid: target.pid,
                window_id: Some(target.window_id),
                max_depth: Some(6),
                include_screenshot: true,
                ..Default::default()
            },
            &GroundingOptions::default(),
        )
        .unwrap();
    assert!(!grounded.marks.is_empty());
    assert!(grounded.annotated_frame_data_url.is_some());

    // Execute targeted background action -> updates BOTH presence, cursor overlay state, AND trajectory!
    let text_mark = grounded
        .marks
        .iter()
        .find(|m| m.role == "AXTextField" && m.element_token.is_some())
        .expect("headless fixture has AXTextField mark");
    let exec_res = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some("cua-e2e-1".to_string()),
            expected_override_epoch: Some(0),
            target: ActionTarget::Window {
                pid: target.pid,
                window_id: target.window_id,
            },
            delivery: InputDeliveryMode::Background,
            action: "set_value".to_string(),
            element_token: text_mark.element_token.clone(),
            text: Some("Fabushi CUA 2.0".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(exec_res.delivered_mode, InputDeliveryMode::Background);
    assert!(runtime.cursor_overlay().state_snapshot().visible);
    assert_eq!(
        runtime.cursor_overlay().state_snapshot().active_session_id.as_deref(),
        Some("cua-e2e-1")
    );

    // Verify state automatically attaches verify_passed onto the recorded trajectory step!
    let verify_res = runtime
        .verify_state(&VerifyStateRequest {
            session_id: Some("cua-e2e-1".to_string()),
            pid: target.pid,
            window_id: target.window_id,
            predicates: vec![StatePredicateDto {
                kind: StatePredicateKind::ElementValueEquals,
                role: Some("AXTextField".to_string()),
                expected_value: Some("Fabushi CUA 2.0".to_string()),
                ..Default::default()
            }],
            timeout_ms: Some(500),
            stable_samples: Some(1),
            include_screenshot: false,
        })
        .await
        .unwrap();
    assert_eq!(verify_res.outcome, VerifyOutcome::Satisfied);

    let traj = runtime
        .trajectory()
        .get_trajectory("cua-e2e-1")
        .expect("trajectory must be automatically recorded for session");
    assert_eq!(traj.steps.len(), 1);
    assert_eq!(traj.steps[0].action_name, "set_value");
    assert_eq!(traj.steps[0].verify_passed, Some(true));
    assert!(traj.steps[0].before_frame_b64.is_some());
    assert!(traj.steps[0].after_frame_b64.is_some());
    assert!(runtime.export_trajectory_json("cua-e2e-1").is_ok());
}

#[test]
fn cursor_overlay_plans_120hz_trajectory_and_tracks_chips_and_stream_liveness() {
    init_headless();
    let presence = Arc::new(CursorPresenceHub::new());
    let spy = Arc::new(SpyOverlayBackend::new());
    let overlay = Arc::new(NativeCursorOverlayManager::with_backend(
        NativeCursorOverlayConfigDto::default(),
        spy,
    ));
    presence.attach_overlay(Arc::clone(&overlay));

    let t0 = 9_000_000i64;
    presence
        .update_at(
            AgentCursorPresenceDto {
                session_id: "ai-motion".to_string(),
                label: "Agent".to_string(),
                x: 80,
                y: 90,
                nx: 0.1,
                ny: 0.1,
                active_action: Some("move".to_string()),
                is_human: false,
                updated_at_ms: t0,
                cursor_shape: Some(gpui_telegram_proto::CursorShape::Arrow),
                ..Default::default()
            },
            t0,
        )
        .unwrap();
    presence
        .update_at(
            AgentCursorPresenceDto {
                session_id: "ai-motion".to_string(),
                label: "Agent".to_string(),
                x: 520,
                y: 340,
                nx: 0.5,
                ny: 0.5,
                active_action: Some("click".to_string()),
                is_human: false,
                updated_at_ms: t0 + 120,
                cursor_shape: Some(gpui_telegram_proto::CursorShape::Pointer),
                key_combo_chip: Some("⌘C".to_string()),
                delivery_chip: Some("bg".to_string()),
                target_chip: Some("som".to_string()),
                target_window_bounds: Some([40, 40, 800, 600]),
                ..Default::default()
            },
            t0 + 120,
        )
        .unwrap();

    let traj = overlay
        .last_planned_trajectory()
        .expect("120Hz trajectory planned on move");
    assert!(traj.samples.len() >= 20);
    let chips = overlay.chips_snapshot();
    assert_eq!(chips.cursor_shape, gpui_telegram_proto::CursorShape::Pointer);
    assert_eq!(chips.key_combo_chip.as_deref(), Some("⌘C"));
    assert_eq!(chips.delivery_chip.as_deref(), Some("bg"));
    assert_eq!(chips.target_chip.as_deref(), Some("som"));
    assert_eq!(chips.target_window_bounds, Some([40, 40, 800, 600]));

    let hub = WindowStreamHub::new(Arc::new(ScreenCaptureEngine::headless()), presence);
    let sess = hub
        .open_session(WindowStreamConfig::for_desktop(Some(0)))
        .expect("open desktop stream");
    let _ = sess.capture_next_frame().expect("capture initial frame");
    let m = sess.metrics();
    assert_eq!(m.frames_captured, 1);
    assert!(m.last_frame_age_ms < 5_000);
}

#[test]
fn local_human_takeover_lease_isolated_from_remote_banner_while_preempting_ai() {
    init_headless();
    let hub = RemoteControlHub::new();

    // 1. Register an active local AI MCP session.
    let ai_sess = make_agent_session("ai-takeover-target");
    hub.acquire_exclusive_lease(ai_sess, false)
        .expect("AI lease acquired");
    assert_eq!(hub.active_count(), 1);
    assert!(hub.has_active_local_human_takeover().is_none());

    // 2. Acquire a local human takeover lease using LOCAL_HUMAN_TAKEOVER_CONTROLLER_PREFIX.
    let human_dto = RemoteSessionDto {
        session_id: "local-human-sess-1".to_string(),
        controller_kind: RemoteControllerKind::OwnDevice,
        controller_name: "Local Human Takeover".to_string(),
        controller_platform: "macos".to_string(),
        controller_id: format!("{LOCAL_HUMAN_TAKEOVER_CONTROLLER_PREFIX}chat-42"),
        target_node_id: "local".to_string(),
        target_device_id: "local-dev".to_string(),
        mode: RemoteControlMode::Desktop,
        ..Default::default()
    };
    assert!(is_local_in_process_session(&human_dto));
    hub.acquire_exclusive_lease(human_dto, true)
        .expect("local human takeover preempts AI");

    // Must NOT appear in external remote banner / tray counts.
    assert!(hub.active_remote_sessions().is_empty());
    assert_eq!(hub.active_remote_count(), 0);
    assert!(hub.has_active_remote_human_desktop_session().is_none());

    // MUST remain tracked by has_active_local_human_takeover() and block new AI leases!
    assert_eq!(
        hub.has_active_local_human_takeover().as_deref(),
        Some("local-human-sess-1")
    );
    let ai_retry = hub.acquire_exclusive_lease(make_agent_session("ai-retry"), false);
    assert!(
        ai_retry.is_err(),
        "local AI must remain preempted while local human takeover holds exclusive lease"
    );

    hub.disconnect_session("local-human-sess-1");
    assert!(hub.has_active_local_human_takeover().is_none());

    // 3. Defensive safeguard: legacy session_id prefix "cua-float-human-" is also treated as local.
    let legacy_human = RemoteSessionDto {
        session_id: "cua-float-human-legacy-1".to_string(),
        controller_kind: RemoteControllerKind::OwnDevice,
        controller_name: "Legacy Floating Takeover".to_string(),
        controller_platform: "macos".to_string(),
        controller_id: "legacy-controller".to_string(),
        target_node_id: "local".to_string(),
        target_device_id: "local-dev".to_string(),
        mode: RemoteControlMode::Desktop,
        ..Default::default()
    };
    assert!(is_local_in_process_session(&legacy_human));
    hub.acquire_exclusive_lease(legacy_human, true)
        .expect("legacy local takeover lease");
    assert_eq!(hub.active_remote_count(), 0);
    assert_eq!(
        hub.has_active_local_human_takeover().as_deref(),
        Some("cua-float-human-legacy-1")
    );
    hub.disconnect_session("cua-float-human-legacy-1");

    // 4. Genuine external OwnDevice session STILL shows up as an active remote session.
    let external_remote = RemoteSessionDto {
        session_id: "remote-own-device-1".to_string(),
        controller_kind: RemoteControllerKind::OwnDevice,
        controller_name: "MacBook Pro".to_string(),
        controller_platform: "macos".to_string(),
        controller_id: "user:999:device:mbp".to_string(),
        target_node_id: "local".to_string(),
        target_device_id: "local-dev".to_string(),
        mode: RemoteControlMode::Desktop,
        ..Default::default()
    };
    assert!(!is_local_in_process_session(&external_remote));
    hub.acquire_exclusive_lease(external_remote, true)
        .expect("external remote lease");
    assert_eq!(hub.active_remote_count(), 1);
    assert_eq!(hub.active_remote_sessions().len(), 1);
    assert_eq!(
        hub.has_active_remote_human_desktop_session().as_deref(),
        Some("remote-own-device-1")
    );
    assert!(hub.has_active_local_human_takeover().is_none());
}

#[tokio::test]
async fn human_takeover_fast_path_zero_pollution_hides_overlay_and_honest_human_cursor() {
    init_headless();
    reset_headless_fixture_state();

    let runtime = FabushiCuaRuntime::headless();
    let target = runtime.list_windows(None).unwrap()[0].clone();
    assert_eq!(runtime.trajectory_revision(), 0);

    // 1. AI action increments trajectory_revision, activates overlay, and tracks active target window.
    let ai_sess = make_agent_session("ai-fast-test-1");
    runtime.control_hub().acquire_exclusive_lease(ai_sess, false).unwrap();
    let ai_res = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some("ai-fast-test-1".to_string()),
            target: ActionTarget::Window {
                pid: target.pid,
                window_id: target.window_id,
            },
            delivery: InputDeliveryMode::Background,
            action: "click".to_string(),
            x: Some(80),
            y: Some(60),
            ..Default::default()
        })
        .await
        .expect("AI window click succeeds");
    assert_eq!(ai_res.delivered_mode, InputDeliveryMode::Background);
    assert_eq!(runtime.trajectory_revision(), 1);
    assert!(runtime.cursor_overlay().state_snapshot().visible);
    assert_eq!(
        runtime.cursor_overlay().active_target_window(),
        Some(target.window_id)
    );

    // 2. Acquire local human takeover lease (preempting AI).
    let human_sid = "cua-float-human-fast-1".to_string();
    runtime
        .control_hub()
        .acquire_exclusive_lease(
            RemoteSessionDto {
                session_id: human_sid.clone(),
                controller_kind: RemoteControllerKind::OwnDevice,
                controller_name: "Fabushi Human Takeover".to_string(),
                controller_platform: "macos".to_string(),
                controller_id: format!("{LOCAL_HUMAN_TAKEOVER_CONTROLLER_PREFIX}chat-99"),
                target_node_id: "local".to_string(),
                target_device_id: "local-dev".to_string(),
                mode: RemoteControlMode::Desktop,
                ..Default::default()
            },
            true,
        )
        .expect("human takeover acquires exclusive lease");

    let rev_before_human = runtime.trajectory_revision();
    let traj_count_before = runtime.list_trajectories().len();

    // Reject stale/unregistered session ID.
    let stale_err = runtime
        .execute_human_takeover_input(&HumanTakeoverInputRequest {
            session_id: "stale-human-session".to_string(),
            target: ActionTarget::Window {
                pid: target.pid,
                window_id: target.window_id,
            },
            kind: HumanTakeoverInputKind::MouseMove {
                x: 10,
                y: 10,
                pressed_button: None,
                modifiers: Vec::new(),
            },
            window_bounds: Some(target.bounds),
        })
        .await;
    assert!(matches!(stale_err, Err(RemoteEngineError::Preempted(_))));

    // Exercise ALL 5 HumanTakeoverInputKind variants (including drag!) on Window target.
    let win_inputs = vec![
        HumanTakeoverInputKind::MouseMove {
            x: 120,
            y: 90,
            pressed_button: None,
            modifiers: Vec::new(),
        },
        HumanTakeoverInputKind::MouseDown {
            x: 120,
            y: 90,
            button: "left".to_string(),
            click_count: 2,
            modifiers: Vec::new(),
        },
        HumanTakeoverInputKind::MouseMove {
            x: 200,
            y: 140,
            pressed_button: Some("left".to_string()),
            modifiers: vec!["shift".to_string()],
        },
        HumanTakeoverInputKind::MouseUp {
            x: 200,
            y: 140,
            button: "left".to_string(),
            click_count: 2,
            modifiers: Vec::new(),
        },
        HumanTakeoverInputKind::Scroll {
            x: 150,
            y: 110,
            dx: 0,
            dy: -6,
            modifiers: Vec::new(),
        },
        HumanTakeoverInputKind::Key {
            action: "type".to_string(),
            key: None,
            text: Some("bhrum".to_string()),
            modifiers: Vec::new(),
        },
    ];
    for kind in win_inputs {
        let out = runtime
            .execute_human_takeover_input(&HumanTakeoverInputRequest {
                session_id: human_sid.clone(),
                target: ActionTarget::Window {
                    pid: target.pid,
                    window_id: target.window_id,
                },
                kind,
                window_bounds: Some(target.bounds),
            })
            .await
            .expect("human takeover window fast input succeeds");
        assert!(out.delivered);
        assert!(out.route.contains("human_fast"));
        assert!(
            !runtime.cursor_overlay().state_snapshot().visible,
            "human takeover must hide native AI cursor overlay"
        );
    }

    // Exercise Desktop target fast path as well.
    let desktop_out = runtime
        .execute_human_takeover_input(&HumanTakeoverInputRequest {
            session_id: human_sid.clone(),
            target: ActionTarget::Desktop {
                display_id: "primary".to_string(),
            },
            kind: HumanTakeoverInputKind::Key {
                action: "press".to_string(),
                key: Some("return".to_string()),
                text: None,
                modifiers: Vec::new(),
            },
            window_bounds: None,
        })
        .await
        .expect("human takeover desktop fast input succeeds");
    assert!(desktop_out.delivered);
    assert_eq!(desktop_out.route, "desktop_hid_human_fast_key");

    // Zero trajectory pollution, zero trajectory_revision bumps, zero is_human=false cursor entries for human!
    assert_eq!(runtime.trajectory_revision(), rev_before_human);
    assert_eq!(runtime.list_trajectories().len(), traj_count_before);
    assert!(runtime.trajectory().get_trajectory(&human_sid).is_none());
    assert!(
        !runtime
            .list_presence()
            .iter()
            .any(|p| p.session_id == human_sid),
        "fast human takeover must not spam cursor presence"
    );

    // 3. Even if legacy execute_targeted_action is invoked under a human session,
    //    record_agent_cursor_rich marks is_human = true and never renders the AI cursor overlay!
    let legacy_res = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some(human_sid.clone()),
            target: ActionTarget::Window {
                pid: target.pid,
                window_id: target.window_id,
            },
            delivery: InputDeliveryMode::Background,
            action: "click".to_string(),
            x: Some(50),
            y: Some(50),
            ..Default::default()
        })
        .await
        .expect("legacy targeted action under human session succeeds");
    assert_eq!(legacy_res.delivered_mode, InputDeliveryMode::Background);
    let human_cursor = runtime
        .list_presence()
        .into_iter()
        .find(|p| p.session_id == human_sid)
        .expect("presence entry recorded for legacy action");
    assert!(
        human_cursor.is_human,
        "record_agent_cursor_rich must set is_human=true for human takeover sessions"
    );
    assert_eq!(human_cursor.badge.as_deref(), Some("Human"));
    assert!(
        !runtime.cursor_overlay().state_snapshot().visible,
        "human session must never show virtual AI cursor overlay"
    );

    // 4. focus_target_window succeeds and hides any active cursor overlay.
    runtime
        .focus_target_window(target.pid, target.window_id)
        .expect("focus_target_window succeeds");
    assert!(!runtime.cursor_overlay().state_snapshot().visible);

    // 5. hide_cursor_overlay_for_session removes presence entry and hides overlay.
    runtime.hide_cursor_overlay_for_session(Some(&human_sid));
    assert!(
        !runtime
            .list_presence()
            .iter()
            .any(|p| p.session_id == human_sid)
    );
    assert!(!runtime.cursor_overlay().state_snapshot().visible);

    // 6. Verify macos_virtual_keycode & macos_ascii_char_keycode map ASCII (including space) accurately and return None for CJK.
    assert_eq!(
        fabushi_remote_engine::input::macos_virtual_keycode(" "),
        Some(0x31)
    );
    assert_eq!(macos_ascii_char_keycode('a'), Some((0x00, false)));
    assert_eq!(macos_ascii_char_keycode('A'), Some((0x00, true)));
    assert_eq!(macos_ascii_char_keycode('!'), Some((0x12, true)));
    assert_eq!(macos_ascii_char_keycode(' '), Some((0x31, false)));
    assert_eq!(macos_ascii_char_keycode('微'), None);
}

#[test]
fn window_stream_60fps_tuning_and_target_idle_clears_on_fresh_frame_after_dedup() {
    init_headless();
    assert_eq!(MAX_STREAM_FPS, 60);

    let mock_backend = Arc::new(HeadlessMockCaptureBackend::default());
    let capture = Arc::new(ScreenCaptureEngine::with_backend(mock_backend.clone()));
    let presence = Arc::new(CursorPresenceHub::new());
    let hub = WindowStreamHub::new(capture, presence);

    let cfg = WindowStreamConfig::for_window(1234, 5678, "WeChat", "Search");
    let session = hub.open_session_with_id("idle-60fps-test", cfg).unwrap();

    // Dynamic tuning supports 45fps / 60fps and clamps values above 60 cleanly.
    let tuned_45 = session.update_tuning(Some(45), Some(960), Some(WindowStreamCodec::Bgra8));
    assert_eq!(tuned_45.max_fps, 45);
    assert_eq!(tuned_45.max_dimension, 960);
    assert_eq!(tuned_45.codec, WindowStreamCodec::Bgra8);

    let tuned_60 = session.update_tuning(Some(120), None, None);
    assert_eq!(tuned_60.max_fps, 60);

    // Frame 1 emitted -> target_idle is false.
    let f1 = session
        .capture_next_frame()
        .unwrap()
        .expect("frame 1 emitted");
    assert_eq!(f1.codec, "bgra8");
    assert!(!session.metrics().target_idle);

    // Deduplicated frame -> frames_deduplicated increments, but target_idle stays false while < 1500ms!
    assert!(session.capture_next_frame().unwrap().is_none());
    let m_dedup = session.metrics();
    assert_eq!(m_dedup.frames_deduplicated, 1);
    assert!(
        !m_dedup.target_idle,
        "frames_deduplicated > 0 must NOT latch target_idle while recent frame is < 1500ms old"
    );

    // After >= 1500ms with no new frame, target_idle flips to true.
    std::thread::sleep(std::time::Duration::from_millis(1_550));
    let m_idle = session.metrics();
    assert!(
        m_idle.target_idle,
        "target_idle should become true once last_frame_age_ms >= 1500 (age={})",
        m_idle.last_frame_age_ms
    );

    // Fresh frame arrives -> target_idle IMMEDIATELY resets to false even with frames_deduplicated >= 1!
    mock_backend.bump_pattern();
    let f2 = session
        .capture_next_frame()
        .unwrap()
        .expect("frame 2 emitted");
    assert_eq!(f2.seq, 2);
    let m_resumed = session.metrics();
    assert_eq!(m_resumed.frames_deduplicated, 1);
    assert!(
        !m_resumed.target_idle,
        "target_idle must clear immediately when live frames resume"
    );
}

struct NotFoundCaptureBackend;

impl ScreenCaptureBackend for NotFoundCaptureBackend {
    fn list_displays(&self) -> EngineResult<Vec<DisplayInfoDto>> {
        Ok(vec![])
    }

    fn capture_display(&self, _idx: u32, _fmt: CaptureFormat) -> EngineResult<CapturedFrame> {
        Err(RemoteEngineError::NotFound(
            "target display closed".to_string(),
        ))
    }

    fn capture_rgba(&self, _idx: u32) -> EngineResult<Option<RgbaImage>> {
        Err(RemoteEngineError::NotFound(
            "target display closed".to_string(),
        ))
    }

    fn capture_window_rgba(&self, window_id: u64) -> EngineResult<Option<RgbaImage>> {
        Err(RemoteEngineError::NotFound(format!(
            "window #{window_id} no longer exists"
        )))
    }
}

#[tokio::test]
async fn trajectory_default_captures_thumbnails_and_downscales_oversized_data_urls() {
    init_headless();
    reset_headless_fixture_state();

    assert!(
        TrajectoryRecorderConfig::default().capture_thumbnails,
        "TrajectoryRecorderConfig::default() must enable capture_thumbnails so production replay has real frames"
    );

    // Without calling set_capture_thumbnails(true), FabushiCuaRuntime::headless() must still
    // automatically capture before_frame_b64, after_frame_b64, and click_marker_frame_b64.
    let runtime = FabushiCuaRuntime::headless();
    let windows = runtime.list_windows(None).unwrap();
    let target = &windows[0];
    let sess = make_agent_session("cua-default-thumb-1");
    let _ = runtime.control_hub().register_session(sess);

    runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some("cua-default-thumb-1".to_string()),
            expected_override_epoch: Some(0),
            target: ActionTarget::Window {
                pid: target.pid,
                window_id: target.window_id,
            },
            delivery: InputDeliveryMode::Background,
            action: "click".to_string(),
            x: Some(120),
            y: Some(80),
            ..Default::default()
        })
        .await
        .expect("targeted click action succeeds");

    let traj = runtime
        .trajectory()
        .get_trajectory("cua-default-thumb-1")
        .expect("trajectory recorded automatically");
    assert_eq!(traj.steps.len(), 1);
    let step = &traj.steps[0];
    let before = step
        .before_frame_b64
        .as_deref()
        .expect("default runtime must record before_frame_b64");
    let after = step
        .after_frame_b64
        .as_deref()
        .expect("default runtime must record after_frame_b64");
    let marker = step
        .click_marker_frame_b64
        .as_deref()
        .expect("default runtime click must render click_marker_frame_b64");
    assert!(!before.is_empty() && !before.starts_with("data:"));
    assert!(!after.is_empty() && !after.starts_with("data:"));
    assert!(!marker.is_empty() && !marker.starts_with("data:"));

    // Oversized data:image/png;base64,... pre-encoded screenshot must be downscaled cleanly instead of dropped!
    let recorder = TrajectoryRecorder::with_config(TrajectoryRecorderConfig {
        max_trajectories: 4,
        max_steps_per_trajectory: 8,
        thumbnail_max_dim: 240,
        thumbnail_max_bytes: 24 * 1024,
        capture_thumbnails: true,
    });
    recorder
        .start_trajectory("traj-downscale", Some(9), "local", "Downscale test")
        .unwrap();
    let mut big_img = RgbaImage::new(640, 480);
    for (x, y, px) in big_img.enumerate_pixels_mut() {
        *px = Rgba([
            ((x * 13 + y * 7) % 256) as u8,
            ((x * 5 + y * 19) % 256) as u8,
            ((x ^ y) % 256) as u8,
            255,
        ]);
    }
    let mut png_bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(big_img)
        .write_to(&mut png_bytes, image::ImageFormat::Png)
        .unwrap();
    let raw_png = png_bytes.into_inner();
    assert!(
        raw_png.len() > 24 * 1024,
        "test fixture PNG should exceed thumbnail_max_bytes (got {})",
        raw_png.len()
    );
    let data_url = format!(
        "data:image/png;base64,{}",
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &raw_png)
    );
    let rec_step = recorder
        .record_step(
            "traj-downscale",
            RecordStepInput {
                action_name: "click".to_string(),
                target_summary: "canvas".to_string(),
                cursor_x: Some(320),
                cursor_y: Some(240),
                cursor_nx: Some(0.5),
                cursor_ny: Some(0.5),
                after_frame_b64: Some(data_url),
                duration_ms: 55,
                ..Default::default()
            },
        )
        .unwrap();
    let clamped = rec_step
        .after_frame_b64
        .as_deref()
        .expect("oversized valid PNG data URL must be downscaled, not dropped");
    assert!(!clamped.starts_with("data:"));
    assert!(clamped.len() <= (24 * 1024 * 4) / 3 + 32);
    assert!(
        rec_step.click_marker_frame_b64.is_some(),
        "click_marker_frame_b64 should be generated from pre-encoded frame fallback"
    );
}

#[tokio::test]
async fn window_stream_pump_closes_with_reason_and_wakes_subscribers_on_terminal_error() {
    init_headless();
    let presence = Arc::new(CursorPresenceHub::new());

    // 1. PermissionDenied immediately marks session closed with permission_denied=true and wakes subscriber.
    let perm_capture = Arc::new(ScreenCaptureEngine::with_backend(Arc::new(
        PermissionDeniedCaptureBackend,
    )));
    let perm_hub = WindowStreamHub::new(perm_capture, presence.clone());
    let perm_session = perm_hub
        .open_session_with_id(
            "perm-denied-stream",
            WindowStreamConfig::for_window(900, 20683, "QuickTime Player", "Movie"),
        )
        .unwrap();
    let mut perm_rx = perm_session.subscribe_latest();
    let perm_handle = perm_session.spawn_background_pump();
    tokio::time::timeout(std::time::Duration::from_secs(2), perm_rx.changed())
        .await
        .expect("subscriber must wake promptly on permission denied")
        .expect("watch channel remains readable");
    let _ = perm_handle.await;
    let perm_m = perm_session.metrics();
    assert!(perm_m.closed);
    assert!(perm_m.permission_denied);
    assert!(
        perm_m
            .close_reason
            .as_deref()
            .is_some_and(|r| r.contains("Screen Recording")),
        "unexpected close_reason: {:?}",
        perm_m.close_reason
    );

    // 2. NotFound (closed window #20683) immediately marks session closed with permission_denied=false.
    let nf_capture = Arc::new(ScreenCaptureEngine::with_backend(Arc::new(
        NotFoundCaptureBackend,
    )));
    let nf_hub = WindowStreamHub::new(nf_capture, presence);
    let nf_session = nf_hub
        .open_session_with_id(
            "not-found-stream",
            WindowStreamConfig::for_window(900, 20683, "QuickTime Player", "Movie"),
        )
        .unwrap();
    let mut nf_rx = nf_session.subscribe_latest();
    let nf_handle = nf_session.spawn_background_pump();
    tokio::time::timeout(std::time::Duration::from_secs(2), nf_rx.changed())
        .await
        .expect("subscriber must wake promptly on window NotFound")
        .expect("watch channel remains readable");
    let _ = nf_handle.await;
    let nf_m = nf_session.metrics();
    assert!(nf_m.closed);
    assert!(!nf_m.permission_denied);
    assert!(
        nf_m.close_reason
            .as_deref()
            .is_some_and(|r| r.contains("20683")),
        "unexpected close_reason: {:?}",
        nf_m.close_reason
    );
}
