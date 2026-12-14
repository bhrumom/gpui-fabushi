//! Integration tests for Fabushi CUA 2.0 Chat-Bound Live Software Floating Windows,
//! strict per-chat binding, user-dismiss respect vs HumanCheckpoint auto-surface,
//! real RenderImage frame decoding & multi-cursor overlays, Consented Session Teleport
//! (zero default selection, sensitive warning & explicit ack, SHA-256 POSIX ustar tar),
//! Trajectory Timeline scrubbing, and System PiP shared state sync.

use std::path::PathBuf;

use base64::Engine as _;
use gpui_telegram_desktop::theme::TdesktopThemePalette;
use gpui_telegram_desktop::views::app_shell::shell_floating_cua::{
    CuaStreamEventOutcome, FloatingComputerStreamState, FloatingCuaConnectionStatus,
    FloatingCuaSourceKind, PendingCuaTeleportModal, ShellCuaRuntimeState, compute_sha256_hex,
};
use gpui_telegram_desktop::views::app_shell::shell_floating_tabs::{
    FloatingTabContent, ShellFloatingTabsState, fence_chat_floating_tabs_context,
};
use gpui_telegram_desktop::views::computer_workbench::{
    decode_frame_payload_to_render_image, raw_bgra8_to_render_image,
};
use gpui_telegram_desktop::views::cua_pip_window::{CuaPipDisplayMode, CuaPipStatus};
use gpui_telegram_proto::computer_contracts::{
    AgentCursorPresenceDto, ComputerWindowStreamEventDto, ComputerWindowStreamEventKind,
    CuaTrajectoryDto, InputDeliveryMode, SandboxStreamAttachmentDto, TakeoverController,
    TeleportItemKind, TrajectoryStepDto,
};
use gpui_telegram_proto::remote_control_contracts::{
    StreamTargetKind, WindowStreamFrameDto, WindowStreamMode, WindowStreamPolicyDto,
    WindowStreamTicketDto,
};

fn sample_png_base64(width: u32, height: u32) -> String {
    let mut img = image::RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgba([(x * 7) as u8, (y * 11) as u8, 200, 255]);
    }
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .expect("encode test PNG");
    base64::engine::general_purpose::STANDARD.encode(buf.into_inner())
}

fn sample_local_window_opened_event(
    chat_id: Option<u64>,
    session_id: &str,
    pid: u32,
    window_id: u64,
) -> ComputerWindowStreamEventDto {
    ComputerWindowStreamEventDto {
        session_id: session_id.to_string(),
        bound_chat_id: chat_id,
        node_id: "local:desktop".to_string(),
        target: StreamTargetKind::Window {
            pid,
            window_id,
            app_name: "Keynote".to_string(),
            title: "Q4 Deck.key".to_string(),
        },
        timestamp_ms: 1_760_000_000_000,
        kind: ComputerWindowStreamEventKind::StreamOpened {
            ticket: None,
            mode: WindowStreamMode::Watch,
            runtime_kind: None,
        },
    }
}

#[test]
fn cua_floating_window_auto_pop_up_bottom_right_and_strict_per_chat_isolation() {
    let mut tabs = ShellFloatingTabsState::new();
    tabs.clamp_windows_to_viewport(840.0, 680.0);

    // Events without bound_chat_id are safely ignored (strict chat binding).
    let no_chat = sample_local_window_opened_event(None, "sess-orphan", 4201, 901);
    assert_eq!(
        tabs.apply_cua_stream_event(&no_chat),
        CuaStreamEventOutcome::IgnoredNoChat
    );
    assert!(tabs.windows.is_empty());

    // StreamOpened on chat 101 auto-pops bottom-right floating software window.
    let ev_101 = sample_local_window_opened_event(Some(101), "sess-101", 4201, 901);
    let win_id = match tabs.apply_cua_stream_event(&ev_101) {
        CuaStreamEventOutcome::Opened {
            chat_id,
            window_id,
            stream_id,
        } => {
            assert_eq!(chat_id, 101);
            assert_eq!(stream_id, "sess-101");
            window_id
        }
        other => panic!("expected Opened, got {other:?}"),
    };

    // Strict per-chat isolation: visible only in chat 101, hidden in chat 202.
    assert_eq!(tabs.windows_for_chat(101).len(), 1);
    assert!(tabs.windows_for_chat(202).is_empty());
    let fw = tabs.windows_for_chat(101)[0];
    assert_eq!(fw.id, win_id);
    assert!(
        fw.pos_x >= 12.0 && fw.pos_x + fw.width <= 840.0 - 12.0 + 0.01,
        "floating window x bounds ({}, {}) must stay inside chat column",
        fw.pos_x,
        fw.width
    );
    assert!(
        fw.pos_y >= 12.0 && fw.pos_y + fw.height <= 680.0 - 16.0 + 0.01,
        "floating window y bounds ({}, {}) must stay inside chat column",
        fw.pos_y,
        fw.height
    );
    // Positioned toward the right half (bottom-right anchor) on an 840px column.
    assert!(
        fw.pos_x > 200.0,
        "expected bottom-right placement, got pos_x={}",
        fw.pos_x
    );

    // Explicit user drag-to-chat rebinds strictly from chat 101 to chat 202.
    assert!(tabs.move_window_to_chat(&win_id, 202));
    assert!(tabs.windows_for_chat(101).is_empty());
    assert_eq!(tabs.windows_for_chat(202).len(), 1);
}

#[test]
fn cua_floating_window_respects_user_dismiss_and_auto_surfaces_on_human_checkpoint() {
    let mut tabs = ShellFloatingTabsState::new();
    let ev_open = sample_local_window_opened_event(Some(55), "sess-alpha", 5100, 77);
    let win_id = match tabs.apply_cua_stream_event(&ev_open) {
        CuaStreamEventOutcome::Opened { window_id, .. } => window_id,
        other => panic!("expected Opened, got {other:?}"),
    };

    // User explicitly closes/dismisses the floating window for this stream.
    let removed = tabs.remove_window(&win_id).expect("window existed");
    assert_eq!(removed.bound_chat_id, 55);
    tabs.mark_cua_stream_dismissed(55, "sess-alpha");
    assert!(tabs.is_cua_stream_dismissed(55, "sess-alpha"));

    // Routine StreamOpened / FrameUpdated / AgentCursorMoved MUST NOT annoyingly re-pop it.
    assert_eq!(
        tabs.apply_cua_stream_event(&ev_open),
        CuaStreamEventOutcome::SuppressedByUserDismiss {
            chat_id: 55,
            stream_id: "sess-alpha".to_string(),
        }
    );
    let frame_ev = ComputerWindowStreamEventDto {
        session_id: "sess-alpha".to_string(),
        bound_chat_id: Some(55),
        node_id: "local:desktop".to_string(),
        target: ev_open.target.clone(),
        timestamp_ms: 1_760_000_000_500,
        kind: ComputerWindowStreamEventKind::FrameUpdated {
            frame: WindowStreamFrameDto {
                session_id: "sess-alpha".to_string(),
                seq: 2,
                timestamp_ms: 1_760_000_000_500,
                width: 16,
                height: 16,
                codec: "png".to_string(),
                is_keyframe: true,
                payload_b64: sample_png_base64(16, 16),
                cursor_overlay: Vec::new(),
                dirty_rect: None,
            },
        },
    };
    assert_eq!(
        tabs.apply_cua_stream_event(&frame_ev),
        CuaStreamEventOutcome::SuppressedByUserDismiss {
            chat_id: 55,
            stream_id: "sess-alpha".to_string(),
        }
    );
    assert!(tabs.windows_for_chat(55).is_empty());

    // HumanCheckpointTriggered MUST override dismissal and auto-surface the window immediately!
    let cp_ev = ComputerWindowStreamEventDto {
        session_id: "sess-alpha".to_string(),
        bound_chat_id: Some(55),
        node_id: "local:desktop".to_string(),
        target: ev_open.target.clone(),
        timestamp_ms: 1_760_000_001_000,
        kind: ComputerWindowStreamEventKind::HumanCheckpointTriggered {
            reason: "2fa_prompt".to_string(),
            message: "Enter authenticator code to continue".to_string(),
        },
    };
    let surfaced_wid = match tabs.apply_cua_stream_event(&cp_ev) {
        CuaStreamEventOutcome::Opened { window_id, .. } => window_id,
        other => panic!("expected checkpoint Opened, got {other:?}"),
    };
    assert!(!tabs.is_cua_stream_dismissed(55, "sess-alpha"));
    let st = tabs
        .cua_stream_state(&surfaced_wid)
        .expect("surfaced stream state");
    assert_eq!(
        st.checkpoint_banner,
        Some((
            "2fa_prompt".to_string(),
            "Enter authenticator code to continue".to_string()
        ))
    );
    assert!(matches!(
        st.status,
        FloatingCuaConnectionStatus::HumanCheckpoint { .. }
    ));

    // Even if user collapses the window, a subsequent HumanCheckpoint uncollapses & raises it.
    assert!(tabs.toggle_collapsed(&surfaced_wid));
    assert!(tabs.windows_for_chat(55)[0].collapsed);
    match tabs.apply_cua_stream_event(&cp_ev) {
        CuaStreamEventOutcome::Updated {
            surfaced_checkpoint,
            ..
        } => assert!(surfaced_checkpoint),
        other => panic!("expected checkpoint Updated, got {other:?}"),
    }
    assert!(!tabs.windows_for_chat(55)[0].collapsed);
}

#[test]
fn cua_floating_window_live_frame_decoding_cursors_and_takeover_transitions() {
    let mut tabs = ShellFloatingTabsState::new();
    let ev_open = sample_local_window_opened_event(Some(88), "sess-live", 7700, 303);
    let win_id = match tabs.apply_cua_stream_event(&ev_open) {
        CuaStreamEventOutcome::Opened { window_id, .. } => window_id,
        other => panic!("expected Opened, got {other:?}"),
    };

    // Valid PNG decodes into a live RenderImage with exact dimensions.
    let png_b64 = sample_png_base64(32, 24);
    let frame_ev = ComputerWindowStreamEventDto {
        session_id: "sess-live".to_string(),
        bound_chat_id: Some(88),
        node_id: "local:desktop".to_string(),
        target: ev_open.target.clone(),
        timestamp_ms: 1_760_000_002_000,
        kind: ComputerWindowStreamEventKind::FrameUpdated {
            frame: WindowStreamFrameDto {
                session_id: "sess-live".to_string(),
                seq: 1,
                timestamp_ms: 1_760_000_002_000,
                width: 32,
                height: 24,
                codec: "png".to_string(),
                is_keyframe: true,
                payload_b64: png_b64,
                cursor_overlay: Vec::new(),
                dirty_rect: None,
            },
        },
    };
    let _ = tabs.apply_cua_stream_event(&frame_ev);
    let st = tabs.cua_stream_state(&win_id).expect("stream state");
    assert!(st.latest_frame.is_some());
    assert_eq!(st.frame_width, 32);
    assert_eq!(st.frame_height, 24);
    assert_eq!(st.status, FloatingCuaConnectionStatus::Live);

    // Invalid/empty/oversized payloads fail closed (never synthesize fake gray frames).
    assert!(decode_frame_payload_to_render_image("png", "not-valid-base64!!!", 0, 0).is_none());
    assert!(raw_bgra8_to_render_image(0, 10, &[]).is_none());
    assert!(raw_bgra8_to_render_image(16, 16, &[0u8; 4]).is_none());
    assert!(raw_bgra8_to_render_image(4, 4, &[255u8; 64]).is_some());

    // Multi-cursor updates upsert by session_id cleanly.
    let cursor_ev_1 = ComputerWindowStreamEventDto {
        session_id: "sess-live".to_string(),
        bound_chat_id: Some(88),
        node_id: "local:desktop".to_string(),
        target: ev_open.target.clone(),
        timestamp_ms: 1_760_000_002_100,
        kind: ComputerWindowStreamEventKind::AgentCursorMoved {
            cursor: AgentCursorPresenceDto {
                session_id: "agent-a".to_string(),
                label: "Fabushi Planner".to_string(),
                x: 100,
                y: 200,
                nx: 0.25,
                ny: 0.5,
                shape: "arrow".to_string(),
                badge: None,
                active_action: Some("click".to_string()),
                is_human: false,
                updated_at_ms: 1_760_000_002_100,
                cursor_shape: Some(gpui_telegram_proto::remote_control_contracts::CursorShape::Pointer),
                motion_style: Some(
                    gpui_telegram_proto::remote_control_contracts::CursorMotionStyle::SignatureArc,
                ),
                key_combo_chip: Some("⌘C".to_string()),
                delivery_chip: Some("Auto".to_string()),
                target_chip: Some("WeChat".to_string()),
                target_window_bounds: Some([100, 80, 900, 700]),
            },
        },
    };
    let _ = tabs.apply_cua_stream_event(&cursor_ev_1);
    assert_eq!(tabs.cua_stream_state(&win_id).unwrap().agent_cursors.len(), 1);
    assert_eq!(
        tabs.cua_stream_state(&win_id).unwrap().target_logical_bounds,
        Some([100, 80, 900, 700])
    );

    // Takeover Watch -> Interactive -> Watch roundtrip.
    let takeover_ev = ComputerWindowStreamEventDto {
        session_id: "sess-live".to_string(),
        bound_chat_id: Some(88),
        node_id: "local:desktop".to_string(),
        target: ev_open.target.clone(),
        timestamp_ms: 1_760_000_002_200,
        kind: ComputerWindowStreamEventKind::TakeoverStateChanged {
            controller: TakeoverController::User,
        },
    };
    let _ = tabs.apply_cua_stream_event(&takeover_ev);
    let st = tabs.cua_stream_state(&win_id).unwrap();
    assert!(st.is_interactive());
    assert_eq!(st.mode, WindowStreamMode::Interactive);
    assert_eq!(st.controller, TakeoverController::User);

    let handback_ev = ComputerWindowStreamEventDto {
        kind: ComputerWindowStreamEventKind::TakeoverStateChanged {
            controller: TakeoverController::Agent,
        },
        ..takeover_ev
    };
    let _ = tabs.apply_cua_stream_event(&handback_ev);
    let st = tabs.cua_stream_state(&win_id).unwrap();
    assert!(!st.is_interactive());
    assert_eq!(st.mode, WindowStreamMode::Watch);
    assert_eq!(st.controller, TakeoverController::Agent);
}

#[test]
fn cua_floating_window_bot_context_summary_never_leaks_media_ticket_secrets() {
    let ticket = WindowStreamTicketDto {
        session_id: "sbx-sess-1".to_string(),
        target: StreamTargetKind::Desktop { display_id: Some(0) },
        media_ws_url: "ws://127.0.0.1:3211/media?ticket=ultra-secret-ticket-999".to_string(),
        ticket_token: Some("ultra-secret-ticket-999".to_string()),
        ticket_expires_at_ms: 1_900_000_000_000,
        codecs: vec!["jpeg".to_string()],
        max_fps: 15,
        max_dimension: 1280,
        interactive: true,
        policy: WindowStreamPolicyDto::default(),
    };
    let attachment = SandboxStreamAttachmentDto {
        sandbox_id: "lume-dev-1".to_string(),
        runtime_kind: "lume_macos".to_string(),
        guestd_endpoint_loopback: "http://127.0.0.1:3211".to_string(),
        media_ticket: Some(ticket),
        capabilities: None,
    };
    let state = FloatingComputerStreamState::new_sandbox(attachment, "macOS Sequoia VM");
    let raw_summary = state.build_bot_context_summary();
    let fenced = fence_chat_floating_tabs_context(42, &raw_summary)
        .expect("non-empty fenced floating context");

    assert!(fenced.contains("<fabushi_chat_floating_tabs nonce=\""));
    assert!(fenced.contains("chat_id=42"));
    assert!(fenced.contains("Lume VM"));
    assert!(fenced.contains("macOS Sequoia VM"));
    assert!(
        !fenced.contains("ultra-secret-ticket-999"),
        "media ticket token must NEVER leak into LLM floating-tab context"
    );
}

#[test]
fn cua_consented_teleport_enforces_unchecked_default_sensitive_ack_and_sha256_tar() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let safe_file = tmp.path().join("report.txt");
    let env_secret = tmp.path().join(".env.production");
    let cookie_db = tmp.path().join("Cookies");
    std::fs::write(&safe_file, b"Quarterly metrics summary").expect("write safe_file");
    std::fs::write(&env_secret, b"API_KEY=redacted-test-value").expect("write env_secret");
    std::fs::write(&cookie_db, b"sqlite-cookie-fixture").expect("write cookie_db");

    let paths: Vec<PathBuf> = vec![safe_file.clone(), env_secret.clone(), cookie_db.clone()];
    let manifest = PendingCuaTeleportModal::build_manifest_from_local_paths(
        "Fabushi Desktop",
        "docker-sbx-42",
        &paths,
    );
    assert_eq!(manifest.items.len(), 3);
    assert_eq!(manifest.items[0].kind, TeleportItemKind::File);
    assert!(!manifest.items[0].is_sensitive());
    assert_eq!(manifest.items[1].kind, TeleportItemKind::CredentialSecret);
    assert!(manifest.items[1].is_sensitive());
    assert_eq!(manifest.items[2].kind, TeleportItemKind::BrowserProfile);
    assert!(manifest.items[2].is_sensitive());

    let mut modal = PendingCuaTeleportModal::from_manifest(101, "float-win-1", manifest, paths);

    // INVARIANT 1: Every item starts strictly UNCHECKED (`default_selected == false`).
    assert!(modal.manifest.items.iter().all(|it| !it.default_selected));
    assert!(modal.selected_item_ids.is_empty());
    assert!(modal.acknowledged_sensitive_ids.is_empty());
    assert!(!modal.can_confirm());

    let safe_id = modal.manifest.items[0].item_id.clone();
    let secret_id = modal.manifest.items[1].item_id.clone();

    // INVARIANT 2: Checking a sensitive item WITHOUT explicit sensitive ack MUST block confirm!
    modal.toggle_item(&secret_id);
    assert!(modal.selected_item_ids.contains(&secret_id));
    assert!(!modal.can_confirm());
    assert!(modal.build_approval_dto(b"dummy").is_err());

    // INVARIANT 3: Explicit sensitive ack unlocks confirm and builds SHA-256 verified POSIX tar!
    modal.toggle_sensitive_ack(&secret_id);
    modal.toggle_item(&safe_id);
    assert!(modal.can_confirm());

    let tar_bytes = modal
        .build_selected_payload_bytes()
        .expect("build POSIX ustar tar payload");
    assert_eq!(tar_bytes.len() % 512, 0, "tar archive must be 512-byte aligned");
    assert_eq!(&tar_bytes[257..263], b"ustar\0");

    let approval = modal
        .build_approval_dto(&tar_bytes)
        .expect("validated approval DTO");
    assert_eq!(approval.sha256_digest, compute_sha256_hex(&tar_bytes));
    assert_eq!(approval.sha256_digest.len(), 64);
    assert_eq!(approval.approved_item_ids.len(), 2);
    assert_eq!(approval.acknowledged_sensitive_ids, vec![secret_id.clone()]);
    modal
        .manifest
        .validate_approval(&approval)
        .expect("proto manifest validation passes");

    // Deselecting the sensitive item automatically clears its acknowledgement.
    modal.toggle_item(&secret_id);
    assert!(!modal.acknowledged_sensitive_ids.contains(&secret_id));
    assert!(modal.can_confirm()); // safe_id is still selected
}

#[test]
fn cua_trajectory_timeline_scrubbing_and_pip_shared_state_sync() {
    let mut state = FloatingComputerStreamState::new_local_window(9001, 44, "Notes", "Sprint");
    let png_b64 = sample_png_base64(24, 16);
    let traj = CuaTrajectoryDto {
        trajectory_id: "traj-77".to_string(),
        chat_id: Some(303),
        node_id: "local:desktop".to_string(),
        title: "Create Sprint Notes".to_string(),
        started_at_ms: 1_760_000_000_000,
        ended_at_ms: Some(1_760_000_003_000),
        steps: vec![
            TrajectoryStepDto {
                step_index: 0,
                timestamp_ms: 1_760_000_001_000,
                action_name: "click".to_string(),
                target_summary: "AXButton 'New Note'".to_string(),
                cursor_x: Some(12),
                cursor_y: Some(8),
                delivery_mode: InputDeliveryMode::Background,
                before_frame_b64: Some(png_b64.clone()),
                after_frame_b64: Some(png_b64.clone()),
                click_marker_frame_b64: Some(png_b64.clone()),
                verify_passed: Some(true),
                verify_summary: Some("Note editor opened".to_string()),
                duration_ms: 320,
            },
            TrajectoryStepDto {
                step_index: 1,
                timestamp_ms: 1_760_000_002_000,
                action_name: "type".to_string(),
                target_summary: "AXTextArea".to_string(),
                cursor_x: Some(18),
                cursor_y: Some(10),
                delivery_mode: InputDeliveryMode::Background,
                before_frame_b64: Some(png_b64.clone()),
                after_frame_b64: Some(png_b64),
                click_marker_frame_b64: None,
                verify_passed: Some(false),
                verify_summary: Some("Focus shifted before commit".to_string()),
                duration_ms: 410,
            },
        ],
        ffmpeg_render_available: false,
    };

    state.set_trajectory(traj.clone());
    assert_eq!(state.selected_trajectory_step().unwrap().step_index, 1);
    state.step_prev();
    assert_eq!(state.selected_trajectory_step().unwrap().step_index, 0);
    state.step_prev(); // clamps at 0
    assert_eq!(state.selected_trajectory_step().unwrap().step_index, 0);
    state.step_next();
    assert_eq!(state.selected_trajectory_step().unwrap().step_index, 1);
    state.scrub_step(99); // clamps to last index
    assert_eq!(state.selected_trajectory_step().unwrap().step_index, 1);

    let mut runtime = ShellCuaRuntimeState::new();
    runtime.record_trajectory(303, traj);
    assert_eq!(
        runtime.latest_trajectory_for_chat(303).unwrap().steps.len(),
        2
    );

    // System PiP shared state sync mirrors mode, presentation, pause, status, and source badge accurately.
    state.controller = TakeoverController::User;
    state.mode = WindowStreamMode::Interactive;
    state.paused = true;
    state.pip_presentation =
        gpui_telegram_desktop::views::cua_pip_window::CuaPipPresentationMode::CompactNotchPill;
    state.last_frame_age_ms = 420;
    state.target_idle = true;
    state.status = FloatingCuaConnectionStatus::HumanCheckpoint {
        reason: "login".to_string(),
        message: "Sign in to workspace".to_string(),
    };
    let pip = state.to_pip_shared_state("float-win-9", 303, false, TdesktopThemePalette::default());
    assert_eq!(pip.window_id, "float-win-9");
    assert_eq!(pip.bound_chat_id, 303);
    assert_eq!(pip.mode, CuaPipDisplayMode::Interactive);
    assert_eq!(
        pip.presentation,
        gpui_telegram_desktop::views::cua_pip_window::CuaPipPresentationMode::CompactNotchPill
    );
    assert!(pip.paused);
    assert_eq!(pip.last_frame_age_ms, 420);
    assert!(pip.target_idle);
    assert_eq!(pip.trajectory_steps_count, 2);
    assert_eq!(pip.source_badge, "Local Window");
    assert!(matches!(pip.status, CuaPipStatus::HumanCheckpoint { .. }));
}

#[test]
fn cua_floating_source_classification_and_non_loopback_sandbox_rejection() {
    let lume = FloatingCuaSourceKind::from_event(
        "lume-vm-1",
        &StreamTargetKind::Desktop { display_id: None },
        Some("lume_macos"),
    );
    assert!(matches!(lume, FloatingCuaSourceKind::LumeVm { .. }));
    assert!(lume.is_sandbox());
    assert_eq!(lume.badge_label(false), "Lume VM");

    let docker = FloatingCuaSourceKind::from_event(
        "sandbox:dev-01",
        &StreamTargetKind::Desktop { display_id: None },
        Some("docker"),
    );
    assert!(matches!(docker, FloatingCuaSourceKind::DockerSandbox { .. }));
    assert!(docker.is_sandbox());
    assert_eq!(docker.badge_label(false), "Docker Sandbox");

    let local = FloatingCuaSourceKind::from_event(
        "local:desktop",
        &StreamTargetKind::Window {
            pid: 1234,
            window_id: 99,
            app_name: "Figma".to_string(),
            title: "Design".to_string(),
        },
        None,
    );
    assert!(matches!(local, FloatingCuaSourceKind::LocalWindow { .. }));
    assert!(!local.is_sandbox());
    assert!(local.is_local_host());

    // Local Desktop targets (including `local:{uid}:{device_id}`, `local_desktop`, and matching
    // local device IDs) MUST classify as `LocalDesktop`, NEVER `RemoteNode`!
    let local_desk_scoped = FloatingCuaSourceKind::from_event_with_local_device(
        "local:100500:dev-ts-90679b1f5f70b7bc",
        &StreamTargetKind::Desktop { display_id: Some(0) },
        None,
        Some("dev-ts-90679b1f5f70b7bc"),
        None,
    );
    assert!(matches!(
        local_desk_scoped,
        FloatingCuaSourceKind::LocalDesktop { display_id: Some(0), .. }
    ));
    assert!(local_desk_scoped.is_local_host());
    assert_eq!(local_desk_scoped.badge_label(false), "Local Desktop");

    let local_desk_alias = FloatingCuaSourceKind::from_event(
        "local_desktop",
        &StreamTargetKind::Desktop { display_id: None },
        None,
    );
    assert!(matches!(
        local_desk_alias,
        FloatingCuaSourceKind::LocalDesktop { .. }
    ));

    let genuine_remote = FloatingCuaSourceKind::from_event_with_local_device(
        "cloud:prod-worker-01",
        &StreamTargetKind::Desktop { display_id: None },
        None,
        Some("dev-ts-90679b1f5f70b7bc"),
        Some("local:100500:dev-ts-90679b1f5f70b7bc"),
    );
    assert!(matches!(genuine_remote, FloatingCuaSourceKind::RemoteNode { .. }));
    assert!(!genuine_remote.is_local_host());

    // Non-loopback sandbox attachment MUST fail closed with honest Unavailable status.
    let bad_attachment = SandboxStreamAttachmentDto {
        sandbox_id: "docker-evil".to_string(),
        runtime_kind: "docker".to_string(),
        guestd_endpoint_loopback: "http://192.168.1.99:3211".to_string(),
        media_ticket: None,
        capabilities: None,
    };
    let bad_state = FloatingComputerStreamState::new_sandbox(bad_attachment, "Evil");
    assert!(matches!(
        bad_state.status,
        FloatingCuaConnectionStatus::Unavailable(_)
    ));

    // FloatingTabContent::ComputerWindowStream uses CUA default size & delegates display_title.
    let content = FloatingTabContent::ComputerWindowStream(bad_state);
    assert_eq!(content.kind_badge(false), "Docker Sandbox");
    assert_eq!(content.display_title(false), "Evil");
}

#[test]
fn cua_auto_pop_system_pip_policy_respects_user_dismiss_and_overrides_on_checkpoint() {
    let mut rt = ShellCuaRuntimeState::new();
    // Brand new stream auto-pops System PiP immediately.
    assert!(rt.should_auto_pop_system_pip("sess-wechat-1", false));

    // Explicit user close suppresses mid-session routine re-pops for that stream ID.
    rt.mark_auto_pip_dismissed("sess-wechat-1");
    assert!(!rt.should_auto_pop_system_pip("sess-wechat-1", false));

    // HumanCheckpointTriggered ALWAYS overrides dismissal so user sees 2FA/login prompt!
    assert!(rt.should_auto_pop_system_pip("sess-wechat-1", true));

    // A brand new CUA session opens cleanly without being blocked by an older dismissed session.
    assert!(rt.should_auto_pop_system_pip("sess-safari-2", false));

    rt.clear_auto_pip_dismissed("sess-wechat-1");
    assert!(rt.should_auto_pop_system_pip("sess-wechat-1", false));
}

#[test]
fn cua_retina_logical_coordinate_mapping_prevents_downscale_overshoot() {
    use gpui_telegram_desktop::views::app_shell::shell_floating_cua::map_normalized_point_to_target_logical;

    // 900x700 logical WeChat window captured at 2x Retina & downscaled to 1280x995 stream frame:
    // Clicking center (0.5, 0.5) MUST map to logical (450, 350), NOT frame pixel (640, 498)!
    let (wx, wy) = map_normalized_point_to_target_logical(
        0.5,
        0.5,
        Some([120, 80, 900, 700]),
        1280,
        995,
        true,
    );
    assert!((wx - 450).abs() <= 1, "expected logical window x~450, got {wx}");
    assert!((wy - 350).abs() <= 1, "expected logical window y~350, got {wy}");

    // Secondary desktop monitor with non-zero origin [1440, 0, 1920, 1080] downscaled to 1280x720:
    let (dx, dy) = map_normalized_point_to_target_logical(
        0.5,
        0.5,
        Some([1440, 0, 1920, 1080]),
        1280,
        720,
        false,
    );
    assert!((dx - 2400).abs() <= 1, "expected desktop logical x~2400, got {dx}");
    assert!((dy - 540).abs() <= 1, "expected desktop logical y~540, got {dy}");
}

#[test]
fn cua_keyboard_release_chord_and_14_cursor_shape_visual_metrics() {
    use gpui::Modifiers;
    use gpui_telegram_desktop::views::computer_workbench::{
        cursor_shape_glyph, cursor_visual_state, is_keyboard_release_chord,
        keyboard_release_chord_hint, resolve_cursor_normalized_xy,
    };
    use gpui_telegram_proto::remote_control_contracts::CursorShape;

    // Control+Option (macOS) / Ctrl+Alt (Win/Linux) triggers keyboard release chord.
    let chord_mods = Modifiers {
        control: true,
        alt: true,
        shift: false,
        platform: false,
        function: false,
    };
    assert!(is_keyboard_release_chord("alt", chord_mods));
    assert!(is_keyboard_release_chord("control", chord_mods));
    assert!(!is_keyboard_release_chord("c", chord_mods));
    assert!(!keyboard_release_chord_hint(true).is_empty());
    assert!(!keyboard_release_chord_hint(false).is_empty());

    // All 14 semantic CursorShapes map to non-empty glyphs.
    for shape in CursorShape::ALL {
        let g = cursor_shape_glyph(Some(shape), shape.as_str());
        assert!(!g.is_empty(), "empty glyph for cursor shape {shape:?}");
    }

    // Active click zeroes idle float offset, activates click ripple & squish, and renders key combo chip.
    let cursor = AgentCursorPresenceDto {
        session_id: "agent-cua".to_string(),
        label: "Fabushi".to_string(),
        x: 300,
        y: 220,
        nx: 0.4,
        ny: 0.4,
        shape: "pointer".to_string(),
        badge: None,
        active_action: Some("click".to_string()),
        is_human: false,
        updated_at_ms: 10_000,
        cursor_shape: Some(CursorShape::Pointer),
        motion_style: None,
        key_combo_chip: Some("⌘C".to_string()),
        delivery_chip: Some("Auto".to_string()),
        target_chip: Some("WeChat".to_string()),
        target_window_bounds: Some([0, 0, 900, 700]),
    };
    let m = cursor_visual_state(&cursor, 10_150);
    assert_eq!(m.shape, CursorShape::Pointer);
    assert_eq!(m.idle_dx, 0.0);
    assert_eq!(m.idle_dy, 0.0);
    assert!(m.show_click_ripple);
    assert!(m.key_combo_alpha > 0.5);
    assert_eq!(resolve_cursor_normalized_xy(&cursor), (0.4, 0.4));

    // When a producer leaves (nx, ny) at (0, 0) while providing real window coords + bounds,
    // resolve_cursor_normalized_xy derives exact window-relative coords instead of pinning to (0,0).
    let unnormalized = AgentCursorPresenceDto {
        x: 550,
        y: 430,
        nx: 0.0,
        ny: 0.0,
        target_window_bounds: Some([100, 80, 900, 700]),
        ..cursor
    };
    let (rx, ry) = resolve_cursor_normalized_xy(&unnormalized);
    assert!((rx - 0.5).abs() < 0.01, "expected rx~0.5, got {rx}");
    assert!((ry - 0.5).abs() < 0.01, "expected ry~0.5, got {ry}");
}

#[test]
fn cua_single_active_surface_invariant_and_compact_dimensions() {
    use gpui_telegram_desktop::views::app_shell::shell_floating_cua::{
        FLOATING_CUA_DEFAULT_H, FLOATING_CUA_DEFAULT_W, compute_adaptive_cua_stream_tuning,
        should_render_in_app_cua_card,
    };
    use gpui_telegram_desktop::views::cua_pip_window::{
        CUA_NOTCH_PILL_H, CUA_NOTCH_PILL_W, CUA_PIP_DEFAULT_H, CUA_PIP_DEFAULT_W,
    };

    // Compact sleek default sizes (never oversized over chat cards).
    assert_eq!(FLOATING_CUA_DEFAULT_W, 328.0);
    assert_eq!(FLOATING_CUA_DEFAULT_H, 220.0);
    assert_eq!(CUA_PIP_DEFAULT_W, 360.0);
    assert_eq!(CUA_PIP_DEFAULT_H, 248.0);
    assert_eq!(CUA_NOTCH_PILL_W, 368.0);
    assert_eq!(CUA_NOTCH_PILL_H, 40.0);

    // Rule 1: Never render in-app floating card while System PiP is open (`pip_open == true`).
    let mut state = FloatingComputerStreamState::new_local_window(501, 77, "WeChat", "bhrum");
    assert!(should_render_in_app_cua_card(&state));
    state.pip_open = true;
    assert!(!should_render_in_app_cua_card(&state));
    let pip_win = state.to_pip_shared_state("w1", 101, true, TdesktopThemePalette::default());
    assert!(pip_win.can_focus_target_app);

    let desk_state = FloatingComputerStreamState::new_local_desktop(None, "Primary Display");
    let pip_desk = desk_state.to_pip_shared_state("w2", 101, false, TdesktopThemePalette::default());
    assert!(!pip_desk.can_focus_target_app);

    // Rule 2: When user is in Fabushi foreground on the bound chat, NEVER auto-pop a duplicate
    // OS System PiP window; promote only when backgrounded/off-chat or explicitly toggled.
    let mut rt = ShellCuaRuntimeState::new();
    assert!(!rt.should_auto_pop_system_pip_for_context("sess-fg", false, true));
    assert!(!rt.should_auto_pop_system_pip_for_context("sess-fg", true, true));
    assert!(rt.should_auto_pop_system_pip_for_context("sess-bg", false, false));
    rt.mark_auto_pip_dismissed("sess-bg");
    assert!(!rt.should_auto_pop_system_pip_for_context("sess-bg", false, false));
    assert!(rt.should_auto_pop_system_pip_for_context("sess-bg", true, false));

    // Adaptive FPS & resolution tuning scales cleanly between Watch, Interactive, and Burst.
    assert_eq!(compute_adaptive_cua_stream_tuning(false, false, 328.0), (15, 720));
    let (int_fps, int_dim) = compute_adaptive_cua_stream_tuning(true, false, 440.0);
    assert_eq!(int_fps, 30);
    assert!((960..=1280).contains(&int_dim), "got int_dim={int_dim}");
    let (burst_fps, burst_dim) = compute_adaptive_cua_stream_tuning(true, true, 440.0);
    assert_eq!(burst_fps, 45);
    assert!((960..=1280).contains(&burst_dim), "got burst_dim={burst_dim}");
}

#[test]
fn cua_coalesced_input_queue_coalesces_moves_sums_scrolls_and_orders_drags_fifo() {
    use gpui_telegram_desktop::views::app_shell::shell_floating_cua::{
        CoalescedInputQueue, DiscreteHumanInput, DrainedHumanInput,
    };

    let mut q = CoalescedInputQueue::new(
        "cua-float-human-test".to_string(),
        StreamTargetKind::Window {
            pid: 99,
            window_id: 1001,
            app_name: "Notes".to_string(),
            title: "Draft".to_string(),
        },
        Some([0, 0, 1000, 800]),
        1000,
        800,
    );

    // 1. 100 rapid pointer moves coalesce down to depth 1 at the latest coordinate.
    for i in 1..=100u32 {
        let f = i as f32 / 100.0;
        q.push_move(f, f * 0.5, None, Vec::new());
    }
    assert!(q.has_pending_move());
    match q.pop_next() {
        Some(DrainedHumanInput::Move(mv)) => {
            assert!((mv.nx - 1.0).abs() < 1e-4);
            assert!((mv.ny - 0.5).abs() < 1e-4);
        }
        other => panic!("expected single coalesced Move, got {other:?}"),
    }
    assert!(!q.has_pending_move());
    assert!(q.pop_next().is_none());

    // 2. Rapid wheel/trackpad scroll deltas sum cleanly at the latest pointer location.
    q.push_scroll(0.2, 0.3, 1.5, -2.0, Vec::new());
    q.push_scroll(0.4, 0.5, 0.5, -3.5, vec!["Shift".to_string()]);
    assert!(q.has_pending_scroll());
    match q.pop_next() {
        Some(DrainedHumanInput::Scroll(sc)) => {
            assert!((sc.nx - 0.4).abs() < 1e-4);
            assert!((sc.ny - 0.5).abs() < 1e-4);
            assert!((sc.dx - 2.0).abs() < 1e-4);
            assert!((sc.dy + 5.5).abs() < 1e-4);
            assert_eq!(sc.modifiers, vec!["Shift".to_string()]);
        }
        other => panic!("expected accumulated Scroll, got {other:?}"),
    }
    assert!(q.pop_next().is_none());

    // 3. Drag sequence causality: Down -> 20 Moves -> Up drains strictly as Down, latest Move, Up.
    q.push_discrete(DiscreteHumanInput::MouseDown {
        nx: 0.1,
        ny: 0.2,
        button: "left".to_string(),
        click_count: 1,
        modifiers: Vec::new(),
    });
    for i in 1..=20u32 {
        q.push_move(
            0.1 + i as f32 * 0.03,
            0.2 + i as f32 * 0.02,
            Some("left".to_string()),
            Vec::new(),
        );
    }
    q.push_discrete(DiscreteHumanInput::MouseUp {
        nx: 0.7,
        ny: 0.6,
        button: "left".to_string(),
        click_count: 1,
        modifiers: Vec::new(),
    });
    assert!(matches!(
        q.pop_next(),
        Some(DrainedHumanInput::Discrete(DiscreteHumanInput::MouseDown { .. }))
    ));
    match q.pop_next() {
        Some(DrainedHumanInput::Move(mv)) => {
            assert_eq!(mv.pressed_button.as_deref(), Some("left"));
            assert!((mv.nx - 0.7).abs() < 1e-3);
            assert!((mv.ny - 0.6).abs() < 1e-3);
        }
        other => panic!("expected coalesced drag Move before MouseUp, got {other:?}"),
    }
    assert!(matches!(
        q.pop_next(),
        Some(DrainedHumanInput::Discrete(DiscreteHumanInput::MouseUp { .. }))
    ));
    assert!(q.pop_next().is_none());

    // 4. Pre-click Move flushes right before Double-Click, followed by Key in strict FIFO order.
    q.push_move(0.2, 0.2, None, Vec::new());
    q.push_move(0.45, 0.55, None, Vec::new());
    q.push_discrete(DiscreteHumanInput::MouseDown {
        nx: 0.45,
        ny: 0.55,
        button: "left".to_string(),
        click_count: 2,
        modifiers: Vec::new(),
    });
    q.push_discrete(DiscreteHumanInput::MouseUp {
        nx: 0.45,
        ny: 0.55,
        button: "left".to_string(),
        click_count: 2,
        modifiers: Vec::new(),
    });
    q.push_discrete(DiscreteHumanInput::Key {
        action: "type".to_string(),
        key: None,
        text: Some("bhrum".to_string()),
        modifiers: Vec::new(),
    });
    assert!(matches!(q.pop_next(), Some(DrainedHumanInput::Move(_))));
    assert!(matches!(
        q.pop_next(),
        Some(DrainedHumanInput::Discrete(DiscreteHumanInput::MouseDown {
            click_count: 2,
            ..
        }))
    ));
    assert!(matches!(
        q.pop_next(),
        Some(DrainedHumanInput::Discrete(DiscreteHumanInput::MouseUp {
            click_count: 2,
            ..
        }))
    ));
    assert!(matches!(
        q.pop_next(),
        Some(DrainedHumanInput::Discrete(DiscreteHumanInput::Key {
            text: Some(ref s),
            ..
        })) if s == "bhrum"
    ));
    assert!(q.pop_next().is_none());

    // 5. Discrete queue stays strictly bounded (<= 64).
    for i in 0..100 {
        q.push_discrete(DiscreteHumanInput::Key {
            action: "type".to_string(),
            key: None,
            text: Some(format!("k{i}")),
            modifiers: Vec::new(),
        });
    }
    assert_eq!(q.discrete_len(), 64);
}

#[test]
fn cua_local_human_takeover_prefix_cursor_suppression_and_lease_guards() {
    use fabushi_remote_engine::control_lease::{
        LOCAL_HUMAN_TAKEOVER_CONTROLLER_PREFIX, is_local_in_process_session,
    };
    use gpui_telegram_client::net::api_computers::shared_remote_engine;
    use gpui_telegram_desktop::views::app_shell::shell_floating_cua::local_human_takeover_controller_id;
    use gpui_telegram_desktop::views::computer_workbench::remote_viewer::cursors::filter_cursors_for_cua_viewport;
    use gpui_telegram_proto::remote_control_contracts::{
        RemoteControlMode, RemoteControllerKind, RemoteSessionDto,
    };

    // 1. Local human takeover controller_id uses canonical prefix and stays silent in remote banner.
    let ctrl_id = local_human_takeover_controller_id(77);
    assert!(ctrl_id.starts_with(LOCAL_HUMAN_TAKEOVER_CONTROLLER_PREFIX));
    let lease_sid = format!("cua-float-human-test-{}", uuid::Uuid::new_v4().simple());
    let dto = RemoteSessionDto {
        session_id: lease_sid.clone(),
        controller_kind: RemoteControllerKind::OwnDevice,
        controller_name: "Fabushi Human Takeover".to_string(),
        controller_platform: std::env::consts::OS.to_string(),
        controller_id: ctrl_id,
        target_node_id: "local:desktop".to_string(),
        target_device_id: "local".to_string(),
        mode: RemoteControlMode::Desktop,
        ..Default::default()
    };
    assert!(
        is_local_in_process_session(&dto),
        "local human takeover must be classified as local in-process so no red remote banner fires"
    );

    // 2. Interactive mode filters out redundant local human takeover cursor ghosts.
    let agent_cursor = AgentCursorPresenceDto {
        session_id: "agent-1".to_string(),
        label: "Fabushi Agent".to_string(),
        x: 100,
        y: 120,
        nx: 0.2,
        ny: 0.2,
        shape: "arrow".to_string(),
        badge: None,
        active_action: Some("click".to_string()),
        is_human: false,
        updated_at_ms: 1000,
        cursor_shape: None,
        motion_style: None,
        key_combo_chip: None,
        delivery_chip: None,
        target_chip: None,
        target_window_bounds: None,
    };
    let human_ghost = AgentCursorPresenceDto {
        session_id: lease_sid.clone(),
        label: "Fabushi Human Takeover".to_string(),
        is_human: false,
        ..agent_cursor.clone()
    };
    let explicit_human = AgentCursorPresenceDto {
        session_id: "human-2".to_string(),
        label: "Human".to_string(),
        is_human: true,
        ..agent_cursor.clone()
    };
    let all = vec![agent_cursor.clone(), human_ghost, explicit_human];
    assert_eq!(filter_cursors_for_cua_viewport(&all, false).len(), 3);
    let filtered = filter_cursors_for_cua_viewport(&all, true);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].session_id, "agent-1");

    // 3. Orphaned lease guards: StreamOpened / TakeoverStateChanged(Agent) NEVER desync an active
    //    human takeover lease into fake Watch mode, and StreamClosed releases the lease cleanly!
    let engine = shared_remote_engine();
    engine
        .hub
        .acquire_exclusive_lease(dto, true)
        .expect("acquire test human takeover lease");

    let mut state = FloatingComputerStreamState::new_local_window(888, 999, "WeChat", "Chat");
    state.human_lease_session_id = Some(lease_sid.clone());
    state.controller = TakeoverController::User;
    state.mode = WindowStreamMode::Interactive;

    let open_ev = sample_local_window_opened_event(Some(77), &state.stream_id, 888, 999);
    state.apply_event_in_place(&open_ev);
    assert!(state.is_interactive(), "StreamOpened must not clobber active human takeover");
    assert_eq!(state.mode, WindowStreamMode::Interactive);

    let agent_ev = ComputerWindowStreamEventDto {
        kind: ComputerWindowStreamEventKind::TakeoverStateChanged {
            controller: TakeoverController::Agent,
        },
        ..open_ev.clone()
    };
    state.apply_event_in_place(&agent_ev);
    assert!(
        state.is_interactive(),
        "TakeoverStateChanged(Agent) must be ignored while human lease is still active in hub"
    );
    assert_eq!(state.human_lease_session_id.as_deref(), Some(lease_sid.as_str()));

    let close_ev = ComputerWindowStreamEventDto {
        kind: ComputerWindowStreamEventKind::StreamClosed {
            reason: "window_closed".to_string(),
        },
        ..open_ev
    };
    state.apply_event_in_place(&close_ev);
    assert!(!state.is_interactive());
    assert!(state.human_lease_session_id.is_none());
    assert!(
        engine.hub.get_session(&lease_sid).is_none(),
        "StreamClosed must disconnect human takeover lease from RemoteControlHub"
    );
}

#[test]
fn cua_raw_bgra8_owned_zero_copy_render_image_validation() {
    use gpui_telegram_desktop::views::computer_workbench::remote_viewer::cursors::raw_bgra8_owned_to_render_image;

    assert!(raw_bgra8_owned_to_render_image(0, 4, Vec::new()).is_none());
    assert!(raw_bgra8_owned_to_render_image(4, 0, Vec::new()).is_none());
    assert!(raw_bgra8_owned_to_render_image(4, 4, vec![0u8; 8]).is_none());
    assert!(raw_bgra8_owned_to_render_image(9000, 1, vec![0u8; 36000]).is_none());
    let img = raw_bgra8_owned_to_render_image(4, 4, vec![0xCCu8; 64]);
    assert!(img.is_some());
}

#[test]
fn cua_trajectory_replay_state_playback_merging_and_no_stuck_connecting() {
    use gpui_telegram_desktop::views::app_shell::shell_floating_cua::{
        FLOATING_CUA_REPLAY_H, FLOATING_CUA_REPLAY_W, merge_cua_trajectories,
    };

    assert!(FLOATING_CUA_REPLAY_W >= 400.0);
    assert!(FLOATING_CUA_REPLAY_H >= 320.0);

    let before_png = sample_png_base64(32, 24);
    let marker_png = sample_png_base64(32, 24);
    let after_png = sample_png_base64(32, 24);

    // 1. Coordinator trajectory without thumbnails merged with local engine trajectory WITH thumbnails
    //    must preserve coordinator metadata while hydrating real frame payloads.
    let coord_traj = CuaTrajectoryDto {
        trajectory_id: "coord-chat-88".to_string(),
        chat_id: Some(88),
        node_id: "local:desktop".to_string(),
        title: "QuickTime Replay".to_string(),
        started_at_ms: 1_765_000_000_000,
        ended_at_ms: Some(1_765_000_002_000),
        steps: vec![TrajectoryStepDto {
            step_index: 0,
            timestamp_ms: 1_765_000_001_000,
            action_name: "click".to_string(),
            target_summary: "Window #20683".to_string(),
            cursor_x: Some(120),
            cursor_y: Some(80),
            delivery_mode: InputDeliveryMode::Background,
            before_frame_b64: None,
            click_marker_frame_b64: None,
            after_frame_b64: None,
            verify_passed: Some(true),
            verify_summary: Some("校验通过".to_string()),
            duration_ms: 666,
        }],
        ffmpeg_render_available: false,
    };
    let engine_traj = CuaTrajectoryDto {
        trajectory_id: "engine-sess-1".to_string(),
        chat_id: None,
        node_id: "local".to_string(),
        title: "Local CUA".to_string(),
        started_at_ms: 1_765_000_000_500,
        ended_at_ms: None,
        steps: vec![TrajectoryStepDto {
            step_index: 0,
            timestamp_ms: 1_765_000_001_100,
            action_name: "click".to_string(),
            target_summary: "window:20683".to_string(),
            cursor_x: Some(120),
            cursor_y: Some(80),
            delivery_mode: InputDeliveryMode::Background,
            before_frame_b64: Some(before_png.clone()),
            click_marker_frame_b64: Some(marker_png.clone()),
            after_frame_b64: Some(after_png.clone()),
            verify_passed: Some(true),
            verify_summary: None,
            duration_ms: 666,
        }],
        ffmpeg_render_available: true,
    };
    let merged = merge_cua_trajectories(Some(coord_traj), Some(engine_traj))
        .expect("merged trajectory must be Some");
    assert_eq!(merged.trajectory_id, "coord-chat-88");
    assert_eq!(merged.chat_id, Some(88));
    assert!(merged.ffmpeg_render_available);
    assert_eq!(merged.steps[0].verify_summary.as_deref(), Some("校验通过"));
    assert_eq!(
        merged.steps[0].before_frame_b64.as_deref(),
        Some(before_png.as_str())
    );
    assert_eq!(
        merged.steps[0].click_marker_frame_b64.as_deref(),
        Some(marker_png.as_str())
    );
    assert_eq!(
        merged.steps[0].after_frame_b64.as_deref(),
        Some(after_png.as_str())
    );

    // 2. Dedicated Trajectory Replay window MUST NEVER start in `Connecting`, MUST open timeline
    //    immediately, and MUST decode `replay_cached_frame` right away.
    let mut replay_state = FloatingComputerStreamState::new_trajectory_replay(merged.clone());
    assert!(replay_state.is_replay_only);
    assert!(replay_state.timeline_open);
    assert!(
        !matches!(replay_state.status, FloatingCuaConnectionStatus::Connecting),
        "replay-only window must never show stuck Connecting status"
    );
    assert!(
        replay_state.replay_cached_frame.is_some(),
        "replay_cached_frame must decode immediately from trajectory thumbnails"
    );
    assert_eq!(replay_state.replay_cached_dims, (32, 24));
    assert_eq!(replay_state.resolved_replay_frame_view(), Some(0));

    // Cycling frame view walks After (0) -> ClickMarker (1) -> Before (2) -> After (0).
    replay_state.cycle_timeline_frame_view();
    assert_eq!(replay_state.timeline_frame_view, 1);
    assert_eq!(replay_state.resolved_replay_frame_view(), Some(1));
    assert!(replay_state.replay_cached_frame.is_some());
    replay_state.cycle_timeline_frame_view();
    assert_eq!(replay_state.timeline_frame_view, 2);
    assert_eq!(replay_state.resolved_replay_frame_view(), Some(2));
    assert!(!replay_state.timeline_show_after);
    replay_state.cycle_timeline_frame_view();
    assert_eq!(replay_state.timeline_frame_view, 0);

    // 3. Single-step trajectory playback animates Before (2) -> ClickMarker (1) -> After (0) -> stops.
    assert!(replay_state.prepare_replay_playback_start());
    assert!(replay_state.timeline_playing);
    assert_eq!(replay_state.timeline_frame_view, 2);
    assert!(replay_state.advance_replay_playback_tick());
    assert_eq!(replay_state.timeline_frame_view, 1);
    assert!(replay_state.advance_replay_playback_tick());
    assert_eq!(replay_state.timeline_frame_view, 0);
    assert!(!replay_state.advance_replay_playback_tick());
    assert!(!replay_state.timeline_playing);

    // 4. Multi-step trajectory playback rewinds from final step to step 0 and steps through cleanly.
    let mut multi = merged;
    let mut step2 = multi.steps[0].clone();
    step2.step_index = 1;
    step2.action_name = "type".to_string();
    multi.steps.push(step2);
    replay_state.set_trajectory(multi);
    replay_state.scrub_step(1);
    assert_eq!(replay_state.timeline_selected_step, Some(1));
    assert!(replay_state.prepare_replay_playback_start());
    assert_eq!(replay_state.timeline_selected_step, Some(0));
    assert!(replay_state.advance_replay_playback_tick());
    assert_eq!(replay_state.timeline_selected_step, Some(1));
    assert!(!replay_state.advance_replay_playback_tick());
    assert!(!replay_state.timeline_playing);
}


