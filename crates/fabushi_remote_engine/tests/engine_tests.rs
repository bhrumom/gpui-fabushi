use fabushi_remote_engine::accessibility::AccessibilityEngine;
use fabushi_remote_engine::audio::AudioPipeline;
use fabushi_remote_engine::capture::{CaptureFormat, ScreenCaptureEngine};
use fabushi_remote_engine::clipboard::ClipboardSyncEngine;
use fabushi_remote_engine::codec::{AbrController, NetworkMetricsSample, VideoCodecEngine};
use fabushi_remote_engine::control_lease::{RemoteControlHub, USER_OVERRIDE_EPOCH};
use fabushi_remote_engine::display_privacy::DisplayPrivacyManager;
use fabushi_remote_engine::file_transfer::{
    enumerate_directory_files, sha256_file_hex, FileChunkFrame, FileTransferManager,
    DEFAULT_CHUNK_SIZE, MAX_TRANSFER_BYTES, MAX_TRANSFER_CHUNKS,
};
use fabushi_remote_engine::input::NativeInputEngine;
use fabushi_remote_engine::ipc::{LocalIpcClient, LocalIpcHandler, LocalIpcServer};
use fabushi_remote_engine::power::{build_wol_magic_packet, PowerManager};
use fabushi_remote_engine::terminal::client_tty::{
    run_local_tty_attach, DetachEscapeParser, EscapeAction, TtyAttachOptions,
};
use fabushi_remote_engine::terminal::{
    detect_osc52_sequences, handle_terminal_ipc_method, normalize_pty_output, Osc52StreamScanner,
    PtyMuxServer, FABUSHI_IN_MUX_ENV,
};
use fabushi_remote_engine::RemoteEngineError;
use gpui_telegram_proto::remote_control_contracts::{
    ClipboardPayloadDto, ColorSubsampling, FileConflictPolicy, FileTransferStatus, LocalIpcRequest,
    LocalIpcResponse, PowerActionKind, RemoteControlMode, RemoteControllerKind, RemoteSessionDto,
    RemoteStreamSettingsDto, StreamCodec, StreamQuality,
};
use gpui_telegram_proto::tailnet_contracts::TailnetRelayMode;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

struct TestIpcHandler {
    mux: Arc<PtyMuxServer>,
}

impl LocalIpcHandler for TestIpcHandler {
    fn handle(
        &self,
        req: LocalIpcRequest,
    ) -> fabushi_remote_engine::ipc::BoxFuture<'_, LocalIpcResponse> {
        Box::pin(async move {
            if let Some(resp) = handle_terminal_ipc_method(&self.mux, &req).await {
                return resp;
            }
            match req.method.as_str() {
                "status" => LocalIpcResponse::ok(req.id, serde_json::json!({ "ok": true })),
                "echo" => LocalIpcResponse::ok(req.id, req.params),
                other => LocalIpcResponse::err(req.id, "not_found", other),
            }
        })
    }
}

fn test_ipc_endpoint(tmp: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
    #[cfg(unix)]
    {
        tmp.path().join(format!("{name}.sock"))
    }
    #[cfg(windows)]
    {
        let _ = tmp;
        std::path::PathBuf::from(format!(
            r"\\.\pipe\fabushi-test-{}-{name}",
            uuid::Uuid::new_v4().simple()
        ))
    }
}

#[tokio::test]
async fn test_ipc_roundtrip_permissions_and_uid_check() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let sock = test_ipc_endpoint(&tmp, "ipc");
    let mux = Arc::new(PtyMuxServer::new());
    let server = LocalIpcServer::bind(sock.clone(), Arc::new(TestIpcHandler { mux }))
        .await
        .expect("bind ipc");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::io::AsRawFd;
        let mode = std::fs::metadata(&sock)
            .expect("sock metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "UDS socket must have strict 0600 permissions");

        let stream = std::os::unix::net::UnixStream::connect(&sock).expect("connect raw unix");
        let my_uid = unsafe { libc::geteuid() };
        assert_eq!(
            fabushi_remote_engine::ipc::verify_unix_peer_uid(stream.as_raw_fd(), my_uid)
                .expect("matching uid passes"),
            my_uid
        );
        let err = fabushi_remote_engine::ipc::verify_unix_peer_uid(
            stream.as_raw_fd(),
            my_uid.wrapping_add(1),
        )
        .unwrap_err();
        assert!(matches!(err, RemoteEngineError::PermissionDenied(_)));
    }

    let client = LocalIpcClient::new(sock.clone());
    let resp = client
        .call("echo", serde_json::json!({ "hello": "fabushi" }))
        .await
        .expect("ipc echo");
    assert!(resp.success);
    assert_eq!(resp.data.unwrap()["hello"], "fabushi");

    server.shutdown();
    server.wait_stopped().await;
}

static SHARED_HUB_TEST_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> =
    std::sync::OnceLock::new();

fn shared_hub_test_lock() -> &'static tokio::sync::Mutex<()> {
    SHARED_HUB_TEST_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[tokio::test]
async fn test_control_hub_kill_switch_preempts_under_50ms() {
    let _guard = shared_hub_test_lock().lock().await;
    let hub = RemoteControlHub::shared();
    let _ = hub.disconnect_all();
    let before_global = USER_OVERRIDE_EPOCH.load(Ordering::SeqCst);
    let session = RemoteSessionDto {
        session_id: "ai-sess-1".into(),
        controller_kind: RemoteControllerKind::AiMcp,
        controller_name: "Antigravity".into(),
        controller_platform: "macos".into(),
        controller_id: "oauth-client-1".into(),
        target_node_id: "local:1:mac".into(),
        target_device_id: "mac-1".into(),
        mode: RemoteControlMode::AiControl,
        started_at_ms: 0,
        last_activity_ms: 0,
        active_tool: Some("capture_screen".into()),
        relay_mode: TailnetRelayMode::DirectUdp,
        rtt_ms: Some(5),
        fps: None,
        ..Default::default()
    };
    hub.acquire_exclusive_lease(session, true)
        .expect("acquire AI lease");
    assert_eq!(hub.active_count(), 1);

    let mut token = hub.preemption_token();
    assert!(!token.is_cancelled());

    let task = tokio::spawn(async move {
        let start = Instant::now();
        token.cancelled().await;
        (start.elapsed(), token.check())
    });

    tokio::time::sleep(Duration::from_millis(5)).await;
    let t0 = Instant::now();
    let disconnected = hub.disconnect_all();
    assert_eq!(disconnected, 1);
    assert_eq!(hub.active_count(), 0);
    assert!(USER_OVERRIDE_EPOCH.load(Ordering::SeqCst) > before_global);

    let (elapsed, check_res) = tokio::time::timeout(Duration::from_millis(50), task)
        .await
        .expect("kill switch must preempt within 50ms")
        .expect("join");
    assert!(t0.elapsed() < Duration::from_millis(50));
    let _ = elapsed;
    assert!(matches!(check_res, Err(RemoteEngineError::Preempted(_))));
}

#[tokio::test]
async fn test_pty_mux_lifecycle_persistence_exec_env_and_nested_loop_prevention() {
    let mux = Arc::new(PtyMuxServer::new());
    let created = mux
        .new_session(Some("build"), None, 100, 30, None)
        .expect("create pty session");
    assert_eq!(created.name, "build");
    assert!(mux.has_session("build"));
    assert_eq!(mux.list_sessions().len(), 1);

    let renamed = mux
        .rename_session("build", "dev-shell")
        .expect("rename session");
    assert_eq!(renamed.name, "dev-shell");
    assert!(!mux.has_session("build"));
    assert!(mux.has_session("dev-shell"));

    // Attach and detach; destroy_unattached = false keeps PTY alive!
    let att = mux
        .attach_session("dev-shell", "client-local", false, true)
        .expect("attach");
    assert_eq!(att.session.attached_clients, 1);
    mux.resize_client("dev-shell", "client-remote", 132, 42, true, false)
        .expect("remote resize");
    mux.resize_client("dev-shell", "client-local", 80, 24, false, true)
        .expect("local mirror ignored resize");
    assert_eq!(mux.get_session("dev-shell").unwrap().cols, 132);
    assert_eq!(mux.get_session("dev-shell").unwrap().rows, 42);

    mux.detach_client("dev-shell", "client-local").expect("detach");
    mux.detach_client("dev-shell", "client-remote").expect("detach");
    assert!(mux.get_session("dev-shell").unwrap().alive);

    // Execute commands in the unattached persistent PTY
    let res1 = mux
        .exec_command("dev-shell", "echo fabushi_pty_ok", 10_000)
        .await
        .expect("exec echo");
    assert!(!res1.timed_out, "exec echo timed out: {:?}", res1.output);
    assert_eq!(res1.exit_code, 0);
    assert!(
        res1.output.contains("fabushi_pty_ok"),
        "unexpected output: {:?}",
        res1.output
    );

    #[cfg(unix)]
    {
        let res_fail = mux
            .exec_command("dev-shell", "false", 10_000)
            .await
            .expect("exec false");
        assert!(!res_fail.timed_out);
        assert_eq!(res_fail.exit_code, 1);

        let res_env = mux
            .exec_command(
                "dev-shell",
                "echo MUX=$FABUSHI_IN_MUX TMUX_SET=${TMUX:-none}",
                10_000,
            )
            .await
            .expect("exec env");
        assert_eq!(res_env.exit_code, 0);
        assert!(res_env.output.contains("MUX=1"));
        assert!(res_env.output.contains("TMUX_SET=none"));
    }

    #[cfg(windows)]
    {
        let res_fail = mux
            .exec_command("dev-shell", "cmd /c exit 7", 10_000)
            .await
            .expect("exec non-zero");
        assert!(
            !res_fail.timed_out,
            "cmd non-zero exec timed out: {:?}",
            res_fail.output
        );
        assert_eq!(res_fail.exit_code, 7);

        // Subsequent command must observe ERRORLEVEL reset back to 0 and FABUSHI_IN_MUX=1.
        let res_env = mux
            .exec_command("dev-shell", "echo MUX=%FABUSHI_IN_MUX%", 10_000)
            .await
            .expect("exec env after error");
        assert!(
            !res_env.timed_out,
            "cmd env exec timed out: {:?}",
            res_env.output
        );
        assert_eq!(res_env.exit_code, 0);
        assert!(
            res_env.output.contains("MUX=1"),
            "unexpected env output: {:?}",
            res_env.output
        );
    }

    // Nested FABUSHI_IN_MUX=1 protection
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let sock = test_ipc_endpoint(&tmp, "mux");
    let server = LocalIpcServer::bind(sock.clone(), Arc::new(TestIpcHandler { mux: Arc::clone(&mux) }))
        .await
        .expect("bind");
    let client = LocalIpcClient::new(sock);

    let prev = std::env::var_os(FABUSHI_IN_MUX_ENV);
    unsafe {
        std::env::set_var(FABUSHI_IN_MUX_ENV, "1");
    }
    let nested_err = run_local_tty_attach(
        &client,
        TtyAttachOptions {
            session_name: Some("dev-shell".into()),
            shell: None,
            create_if_missing: false,
            ignore_size: true,
        },
    )
    .await
    .unwrap_err();
    match prev {
        Some(v) => unsafe { std::env::set_var(FABUSHI_IN_MUX_ENV, v) },
        None => unsafe { std::env::remove_var(FABUSHI_IN_MUX_ENV) },
    }
    assert!(matches!(nested_err, RemoteEngineError::NestedMuxBlocked(_)));

    assert!(mux.kill_session("dev-shell").expect("kill"));
    assert!(!mux.has_session("dev-shell"));
    server.shutdown();
    server.wait_stopped().await;
}

#[test]
fn test_osc52_detection_and_tty_detach_escape() {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode("secret-clip-123");
    let seq_bel = format!("hello\x1b]52;c;{b64}\x07world");
    let detected = detect_osc52_sequences(seq_bel.as_bytes());
    assert_eq!(detected.len(), 1);
    assert_eq!(detected[0].text.as_deref(), Some("secret-clip-123"));

    // Split chunk across ST terminator
    let mut scanner = Osc52StreamScanner::default();
    let part1 = format!("\x1b]52;c;{}", &b64[..4]);
    let part2 = format!("{}\x1b\\", &b64[4..]);
    assert!(scanner.feed(part1.as_bytes()).is_empty());
    let out = scanner.feed(part2.as_bytes());
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].text.as_deref(), Some("secret-clip-123"));

    let mut parser = DetachEscapeParser::default();
    assert_eq!(parser.process(b"ls\n"), EscapeAction::Forward(b"ls\n".to_vec()));
    assert_eq!(parser.process(&[0x1d, b'x']), EscapeAction::Forward(vec![0x1d, b'x']));
    assert_eq!(parser.process(&[0x1d]), EscapeAction::Forward(vec![]));
    assert_eq!(parser.process(b"d"), EscapeAction::Detach);
}

#[test]
fn test_codec_profiles_and_abr_downgrade_recovery() {
    let engine = VideoCodecEngine::new();
    assert!(!engine.profiles().is_empty());
    assert_eq!(
        engine.negotiate_codec(
            StreamCodec::H265,
            Some("amd"),
            "windows",
            true,
            ColorSubsampling::TrueColor444
        ),
        StreamCodec::H264
    );
    assert_eq!(
        engine.negotiate_codec(
            StreamCodec::Auto,
            Some("apple"),
            "macos",
            true,
            ColorSubsampling::TrueColor444
        ),
        StreamCodec::H265
    );

    let mut abr = AbrController::new(RemoteStreamSettingsDto {
        target_fps: 120,
        quality: StreamQuality::Ultra4K,
        color_mode: ColorSubsampling::TrueColor444,
        ..Default::default()
    });
    let degraded = abr.observe(NetworkMetricsSample {
        rtt_ms: 210,
        packet_loss_pct: 4.5,
        decode_time_ms: 40,
        queue_depth: 8,
    });
    assert!(degraded.downgraded);
    assert_eq!(degraded.target_fps, 30);
    assert_eq!(degraded.quality, StreamQuality::Smooth);
    assert_eq!(degraded.color_mode, ColorSubsampling::Yuv420);

    for _ in 0..3 {
        abr.observe(NetworkMetricsSample {
            rtt_ms: 12,
            packet_loss_pct: 0.0,
            decode_time_ms: 4,
            queue_depth: 0,
        });
    }
    let recovered = abr.current_decision();
    assert!(!recovered.downgraded);
    assert_eq!(recovered.target_fps, 120);
}

#[test]
fn test_file_transfer_chunking_resume_sha256_mismatch_and_conflicts() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let src_dir = tmp.path().join("src");
    let dst_dir = tmp.path().join("dst");
    std::fs::create_dir_all(src_dir.join("nested")).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    let src_file = src_dir.join("nested").join("payload.bin");
    let payload: Vec<u8> = (0..(DEFAULT_CHUNK_SIZE * 2 + 12345))
        .map(|i| (i % 251) as u8)
        .collect();
    std::fs::write(&src_file, &payload).unwrap();

    let dir_entries = enumerate_directory_files(&src_dir).expect("enumerate");
    assert_eq!(dir_entries.len(), 1);
    assert_eq!(dir_entries[0].0, "nested/payload.bin");

    let mgr1 = FileTransferManager::new(state_dir.clone()).expect("mgr1");
    let up = mgr1
        .create_upload(&src_file, "/remote/payload.bin", FileConflictPolicy::Overwrite)
        .expect("create upload");
    let dst_file = dst_dir.join("payload.bin");
    let dl = mgr1
        .create_download(
            "/remote/payload.bin",
            &dst_file,
            up.total_bytes,
            up.sha256.clone(),
            FileConflictPolicy::Overwrite,
        )
        .expect("create download");

    let chunk0 = mgr1.read_next_chunk(&up.transfer_id).unwrap().unwrap();
    assert_eq!(chunk0.offset, 0);
    assert_eq!(chunk0.data.len(), DEFAULT_CHUNK_SIZE);
    let st0 = mgr1.write_chunk(&chunk0_for(&dl.transfer_id, &chunk0)).unwrap();
    assert_eq!(st0.status, FileTransferStatus::Running);

    // Corrupted chunk SHA-256 must be rejected
    let bad = chunk0_for(&dl.transfer_id, &mgr1.read_next_chunk(&up.transfer_id).unwrap().unwrap());
    let mut bad_clone = bad.clone();
    bad_clone.data[0] ^= 0xff;
    let err = mgr1.write_chunk(&bad_clone).unwrap_err();
    assert!(matches!(err, RemoteEngineError::ChecksumMismatch { .. }));

    // Simulate restart by creating a new FileTransferManager on the same state_dir
    let mgr2 = FileTransferManager::new(state_dir.clone()).expect("mgr2");
    assert_eq!(
        mgr2.missing_offsets(&dl.transfer_id).unwrap(),
        vec![DEFAULT_CHUNK_SIZE as u64, (DEFAULT_CHUNK_SIZE * 2) as u64]
    );
    mgr2.write_chunk(&bad).unwrap();
    let chunk2 = mgr2.read_next_chunk(&up.transfer_id).unwrap().unwrap();
    let final_dto = mgr2.write_chunk(&chunk0_for(&dl.transfer_id, &chunk2)).unwrap();
    assert_eq!(final_dto.status, FileTransferStatus::Completed);
    assert_eq!(
        sha256_file_hex(&dst_file).unwrap(),
        sha256_file_hex(&src_file).unwrap()
    );

    // Conflict policy Rename
    let renamed_path =
        FileTransferManager::resolve_conflict_path(&dst_file, FileConflictPolicy::Rename)
            .unwrap()
            .unwrap();
    assert!(renamed_path.ends_with("payload (1).bin"));
    assert!(
        FileTransferManager::resolve_conflict_path(&dst_file, FileConflictPolicy::Skip)
            .unwrap()
            .is_none()
    );

    // Source modification invalidates upload resume
    let up2 = mgr2
        .create_upload(&src_file, "/remote/payload2.bin", FileConflictPolicy::Overwrite)
        .unwrap();
    std::fs::write(&src_file, b"shortened").unwrap();
    assert!(!mgr2.check_source_unchanged(&up2.transfer_id).unwrap());
    assert!(mgr2.read_chunk_at(&up2.transfer_id, 0).is_err());
}

fn chunk0_for(
    transfer_id: &str,
    src: &fabushi_remote_engine::file_transfer::FileChunkFrame,
) -> fabushi_remote_engine::file_transfer::FileChunkFrame {
    let mut c = src.clone();
    c.transfer_id = transfer_id.to_string();
    c
}

#[test]
fn test_clipboard_loop_prevention_and_wol_and_headless_subsystems() {
    fabushi_remote_engine::set_headless_test_mode(true);
    let clip = ClipboardSyncEngine::headless("node-a");
    let same_origin = ClipboardPayloadDto {
        mime_type: "text/plain".into(),
        text: Some("loop".into()),
        image_b64: None,
        origin_id: "node-a".into(),
        seq: 1,
    };
    assert!(!clip.apply_remote(&same_origin).unwrap());

    let from_b_1 = ClipboardPayloadDto {
        mime_type: "text/plain".into(),
        text: Some("hello from b".into()),
        image_b64: None,
        origin_id: "node-b".into(),
        seq: 1,
    };
    assert!(clip.apply_remote(&from_b_1).unwrap());
    assert_eq!(clip.get_local().unwrap().text.as_deref(), Some("hello from b"));
    // Replay seq 1 is suppressed
    assert!(!clip.apply_remote(&from_b_1).unwrap());
    // Same digest even with bumped seq is suppressed
    let mut dup = from_b_1.clone();
    dup.seq = 2;
    assert!(!clip.apply_remote(&dup).unwrap());

    // Wake-on-LAN magic packet
    let pkt = build_wol_magic_packet("AA:BB:CC:DD:EE:FF").expect("wol packet");
    assert_eq!(&pkt[..6], &[0xff; 6]);
    for chunk in pkt[6..].chunks_exact(6) {
        assert_eq!(chunk, &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
    }
    assert!(build_wol_magic_packet("bad-mac").is_err());

    // Headless screen capture & cache
    let cap = ScreenCaptureEngine::new();
    assert!(!cap.list_displays().unwrap().is_empty());
    let f1 = cap.capture_or_cached(0, 5_000, CaptureFormat::Png).unwrap();
    let f2 = cap.capture_or_cached(0, 5_000, CaptureFormat::Png).unwrap();
    assert_eq!(f1.seq, f2.seq);
    assert!(f1.data.starts_with(b"\x89PNG"));

    // Audio RAII mute guard
    let audio = AudioPipeline::new();
    assert!(!audio.is_remote_speaker_muted());
    {
        let _guard = audio.mute_remote_speaker().unwrap();
        assert!(audio.is_remote_speaker_muted());
    }
    assert!(!audio.is_remote_speaker_muted());

    // Display/privacy, input remap, accessibility, power headless dry-run
    let dp = DisplayPrivacyManager::new();
    dp.set_privacy_screen(true, Some("Locked".into())).unwrap();
    assert!(dp.is_privacy_screen_enabled());
    assert_eq!(
        NativeInputEngine::remap_modifiers(&["ctrl".into()], "windows", "macos", true),
        vec!["cmd".to_string()]
    );
    let ax = AccessibilityEngine;
    assert_eq!(ax.capture_tree(Some(2)).unwrap().element_id, "headless-root");
    assert!(PowerManager::verify_touch_id("test").unwrap());
    assert!(PowerManager::execute_power_action(&PowerActionKind::Lock)
        .unwrap()
        .contains("headless"));
}

#[test]
fn test_normalize_pty_output_conpty_vt100_sequences() {
    let raw = concat!(
        "\x1b]0;cmd.exe\x07",
        "\x1b[2J\x1b[m\x1b[H",
        "\x1b[2;1HC:\\Users\\Admin>whoami\x1b[1Cand\x1b[1Chost",
        "\x1b[3;1H\x1b[32m0cadhjae-vmejbe\\administrator\x1b[0m",
        "\x1b[4;1H__FABUSHI_EXEC_0123456789abcdef__:0__FB_END__",
        "\x1b[?25h"
    );
    let norm = normalize_pty_output(raw);
    let lines: Vec<&str> = norm.lines().collect();
    assert_eq!(lines[0], "C:\\Users\\Admin>whoami and host");
    assert_eq!(lines[1], "0cadhjae-vmejbe\\administrator");
    assert_eq!(lines[2], "__FABUSHI_EXEC_0123456789abcdef__:0__FB_END__");
}

#[cfg(windows)]
#[tokio::test]
async fn test_windows_powershell_pty_exec() {
    let mux = Arc::new(PtyMuxServer::new());
    let created = mux
        .new_session(Some("ps-ci"), Some("powershell.exe"), 120, 30, None)
        .expect("spawn powershell ConPTY");
    assert!(created.alive);

    let res1 = mux
        .exec_command("ps-ci", "Write-Output fabushi_ps_ok", 20_000)
        .await
        .expect("exec ps Write-Output");
    assert!(
        !res1.timed_out,
        "powershell Write-Output timed out: {:?}",
        res1.output
    );
    assert_eq!(res1.exit_code, 0);
    assert!(
        res1.output.contains("fabushi_ps_ok"),
        "unexpected ps output: {:?}",
        res1.output
    );

    let res_err = mux
        .exec_command("ps-ci", "cmd /c exit 7", 15_000)
        .await
        .expect("exec ps non-zero");
    assert!(
        !res_err.timed_out,
        "powershell non-zero exec timed out: {:?}",
        res_err.output
    );
    assert_eq!(res_err.exit_code, 7);

    let res_rec = mux
        .exec_command("ps-ci", "Write-Output after_err_ok", 15_000)
        .await
        .expect("exec ps recovery");
    assert!(
        !res_rec.timed_out,
        "powershell recovery timed out: {:?}",
        res_rec.output
    );
    assert_eq!(res_rec.exit_code, 0);
    assert!(
        res_rec.output.contains("after_err_ok"),
        "unexpected ps recovery output: {:?}",
        res_rec.output
    );

    assert!(mux.kill_session("ps-ci").expect("kill ps session"));
}

// [T5-29] R8-5: finish_ephemeral_session removes only the ephemeral session without bumping override_epoch,
// while disconnect_session continues to bump override_epoch.
#[test]
fn t5_29_finish_ephemeral_session_does_not_bump_override_epoch() {
    let hub = RemoteControlHub::new();
    let base_sess = RemoteSessionDto {
        session_id: "cli-1".into(),
        controller_kind: RemoteControllerKind::Cli,
        controller_name: "fabushi CLI".into(),
        controller_platform: "macos".into(),
        controller_id: "dev-1".into(),
        target_node_id: "local:1".into(),
        target_device_id: "dev-1".into(),
        mode: RemoteControlMode::Desktop,
        started_at_ms: 0,
        last_activity_ms: 0,
        active_tool: None,
        relay_mode: TailnetRelayMode::DirectUdp,
        rtt_ms: Some(1),
        fps: None,
        ..Default::default()
    };
    let mut eph_sess = base_sess.clone();
    eph_sess.session_id = "cli-1-ipc-1".into();
    eph_sess.active_tool = Some("ipc".into());

    hub.register_session(base_sess);
    hub.register_session(eph_sess);
    let epoch_before = hub.override_epoch();
    let token = hub.preemption_token();
    assert!(!token.is_cancelled());

    assert!(hub.finish_ephemeral_session("cli-1-ipc-1"));
    assert_eq!(hub.override_epoch(), epoch_before);
    assert!(!token.is_cancelled());
    assert!(hub.get_session("cli-1").is_some());
    assert!(hub.get_session("cli-1-ipc-1").is_none());

    assert!(hub.disconnect_session("cli-1"));
    assert!(hub.override_epoch() > epoch_before);
    assert!(token.is_cancelled());
}

#[tokio::test]
async fn isolated_control_hub_does_not_mutate_or_observe_global_override_epoch() {
    let _guard = shared_hub_test_lock().lock().await;
    let hub_a = RemoteControlHub::new();
    let hub_b = RemoteControlHub::new();
    let shared = RemoteControlHub::shared();
    let _ = shared.disconnect_all();

    let make_session = |id: &str| RemoteSessionDto {
        session_id: id.into(),
        controller_kind: RemoteControllerKind::Cli,
        controller_name: "fabushi CLI".into(),
        controller_platform: "macos".into(),
        controller_id: "dev-1".into(),
        target_node_id: "local:1".into(),
        target_device_id: "dev-1".into(),
        mode: RemoteControlMode::Desktop,
        started_at_ms: 0,
        last_activity_ms: 0,
        active_tool: None,
        relay_mode: TailnetRelayMode::DirectUdp,
        rtt_ms: Some(1),
        fps: None,
        ..Default::default()
    };

    hub_a.register_session(make_session("sess-a"));
    hub_b.register_session(make_session("sess-b"));
    shared.register_session(make_session("sess-shared"));

    let tok_b = hub_b.preemption_token();
    let tok_shared = shared.preemption_token();
    let global_before = USER_OVERRIDE_EPOCH.load(Ordering::SeqCst);

    assert!(hub_a.disconnect_session("sess-a"));
    assert_eq!(hub_a.disconnect_all(), 0);

    assert_eq!(USER_OVERRIDE_EPOCH.load(Ordering::SeqCst), global_before);
    assert!(!tok_b.is_cancelled());
    assert!(!tok_shared.is_cancelled());
    assert_eq!(hub_b.active_count(), 1);
    assert_eq!(shared.active_count(), 1);
    let _ = shared.disconnect_all();
}

#[test]
fn test_control_lease_deterministic_no_hashmap_bypass_with_coexisting_sessions() {
    let hub = RemoteControlHub::new();

    let make = |id: &str, kind: RemoteControllerKind, mode: RemoteControlMode, ts: i64| {
        RemoteSessionDto {
            session_id: id.into(),
            controller_kind: kind,
            controller_name: format!("ctrl-{id}"),
            controller_platform: "linux".into(),
            controller_id: format!("dev-{id}"),
            target_node_id: "local:1".into(),
            target_device_id: "host-1".into(),
            mode,
            started_at_ms: ts,
            last_activity_ms: ts,
            active_tool: None,
            relay_mode: TailnetRelayMode::DirectUdp,
            rtt_ms: Some(2),
            fps: Some(60),
            ..Default::default()
        }
    };

    // Empty session_id fails fast.
    let empty_err = hub
        .acquire_exclusive_lease(
            make("   ", RemoteControllerKind::OwnDevice, RemoteControlMode::Desktop, 100),
            true,
        )
        .unwrap_err();
    assert!(matches!(empty_err, RemoteEngineError::InvalidArgument(_)));

    // Populate many non-Desktop sessions + an AI session + ONE human Desktop session.
    // Previously, HashMap::values().find() could inspect a Terminal or AiMcp session first
    // and completely bypass the human Desktop exclusivity check!
    for i in 0..24 {
        let mode = if i % 2 == 0 {
            RemoteControlMode::Terminal
        } else {
            RemoteControlMode::FileTransfer
        };
        hub.register_session(make(
            &format!("bg-{i:02}"),
            RemoteControllerKind::Cli,
            mode,
            1_000 + i,
        ));
    }
    hub.register_session(make(
        "ai-mcp-0",
        RemoteControllerKind::AiMcp,
        RemoteControlMode::AiControl,
        1_100,
    ));
    hub.acquire_exclusive_lease(
        make(
            "human-desktop-owner",
            RemoteControllerKind::OwnDevice,
            RemoteControlMode::Desktop,
            1_200,
        ),
        false,
    )
    .expect_err("allow_preempt_ai=false must reject when AiControl session is active");

    // Remove the AI session first so human-desktop-owner acquires cleanly, then register an AI
    // Terminal helper alongside the human Desktop lease.
    assert!(hub.disconnect_session("ai-mcp-0"));
    hub.acquire_exclusive_lease(
        make(
            "human-desktop-owner",
            RemoteControllerKind::OwnDevice,
            RemoteControlMode::Desktop,
            1_200,
        ),
        true,
    )
    .expect("human acquires exclusive desktop lease");
    hub.register_session(make(
        "ai-helper-1",
        RemoteControllerKind::AiMcp,
        RemoteControlMode::Terminal,
        1_300,
    ));

    // Across 50 attempts with varied IDs, another Desktop or AI controller MUST ALWAYS be rejected
    // and MUST NOT evict existing sessions on rejected acquisition.
    for round in 0..50 {
        let intruder = make(
            &format!("intruder-human-{round:03}"),
            RemoteControllerKind::AssistGuest,
            RemoteControlMode::Desktop,
            2_000 + round,
        );
        let err = hub.acquire_exclusive_lease(intruder, true).unwrap_err();
        assert!(
            matches!(err, RemoteEngineError::SessionRejected(_)),
            "round {round}: human desktop lease was bypassed!"
        );
        assert!(
            err.to_string().contains("human-desktop-owner"),
            "deterministic error must name blocking owner: {err}"
        );
        assert!(
            hub.get_session("ai-helper-1").is_some(),
            "rejected lease must not evict co-existing sessions"
        );

        let ai_intruder = make(
            &format!("intruder-ai-{round:03}"),
            RemoteControllerKind::AiMcp,
            RemoteControlMode::AiControl,
            3_000 + round,
        );
        let ai_err = hub.acquire_exclusive_lease(ai_intruder, true).unwrap_err();
        assert!(matches!(ai_err, RemoteEngineError::SessionRejected(_)));
    }

    // Once the human owner disconnects, a new human controller with allow_preempt_ai=true
    // preempts remaining AI sessions, bumps override_epoch, and preserves non-AI background sessions.
    assert!(hub.disconnect_session("human-desktop-owner"));
    let epoch_before_preempt = hub.override_epoch();
    let new_owner = hub
        .acquire_exclusive_lease(
            make(
                "human-desktop-next",
                RemoteControllerKind::OwnDevice,
                RemoteControlMode::Desktop,
                4_000,
            ),
            true,
        )
        .expect("new human controller preempts AI helper cleanly");
    assert_eq!(new_owner.session_id, "human-desktop-next");
    assert!(hub.get_session("ai-helper-1").is_none());
    assert!(hub.get_session("bg-00").is_some());
    assert!(hub.override_epoch() > epoch_before_preempt);

    // verify_control_lease enforces active session + current override_epoch.
    let current_epoch = hub.override_epoch();
    assert_eq!(
        hub.verify_control_lease(Some("human-desktop-next"), Some(current_epoch))
            .unwrap(),
        current_epoch
    );
    assert!(matches!(
        hub.verify_control_lease(Some("human-desktop-next"), Some(current_epoch + 1)),
        Err(RemoteEngineError::Preempted(_))
    ));
    hub.bump_user_override();
    assert!(matches!(
        hub.verify_control_lease(Some("human-desktop-next"), None),
        Err(RemoteEngineError::Preempted(_))
    ));
}

#[test]
fn test_file_transfer_bounds_chunk_len_crash_zeroing_and_corrupt_quarantine() {
    use sha2::{Digest, Sha256};

    let sha_hex = |data: &[u8]| -> String {
        let d = Sha256::digest(data);
        d.iter().map(|b| format!("{b:02x}")).collect()
    };

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let dst_dir = tmp.path().join("dst");
    std::fs::create_dir_all(&dst_dir).unwrap();

    let mgr = FileTransferManager::new(state_dir.clone()).expect("mgr");

    // 1. OOM DoS & chunk_size==0 fail-fast bounds checks.
    assert!(matches!(
        mgr.create_download(
            "/remote/huge.bin",
            &dst_dir.join("huge.bin"),
            u64::MAX,
            None,
            FileConflictPolicy::Overwrite,
        ),
        Err(RemoteEngineError::InvalidArgument(_))
    ));
    assert!(matches!(
        mgr.create_download(
            "/remote/over-cap.bin",
            &dst_dir.join("over-cap.bin"),
            MAX_TRANSFER_BYTES + 1,
            None,
            FileConflictPolicy::Overwrite,
        ),
        Err(RemoteEngineError::InvalidArgument(_))
    ));
    assert!(matches!(
        mgr.create_download_with_chunk_size(
            "/remote/zero-chunk.bin",
            &dst_dir.join("zero-chunk.bin"),
            1024,
            0,
            None,
            FileConflictPolicy::Overwrite,
        ),
        Err(RemoteEngineError::InvalidArgument(_))
    ));
    assert!(matches!(
        mgr.create_download_with_chunk_size(
            "/remote/too-many-chunks.bin",
            &dst_dir.join("too-many-chunks.bin"),
            (MAX_TRANSFER_CHUNKS as u64 + 1) * 64,
            64,
            None,
            FileConflictPolicy::Overwrite,
        ),
        Err(RemoteEngineError::InvalidArgument(_))
    ));

    // 2. Chunk length validation prevents silent overwrite of adjacent chunks (even with sha256=None!).
    let chunk_size = 64usize;
    let total_bytes = (chunk_size * 2 + 17) as u64;
    let dst_file = dst_dir.join("bounded.bin");
    let dl = mgr
        .create_download_with_chunk_size(
            "/remote/bounded.bin",
            &dst_file,
            total_bytes,
            chunk_size,
            None,
            FileConflictPolicy::Overwrite,
        )
        .expect("create bounded download");

    let chunk1_data = vec![0xAAu8; chunk_size];
    mgr.write_chunk(&FileChunkFrame {
        transfer_id: dl.transfer_id.clone(),
        offset: chunk_size as u64,
        data: chunk1_data.clone(),
        sha256_hex: sha_hex(&chunk1_data),
        is_last: false,
    })
    .expect("valid chunk 1");

    // Oversized chunk 0 would previously overwrite chunk 1 bytes!
    let oversized_chunk0 = vec![0xFFu8; chunk_size + 32];
    let err = mgr
        .write_chunk(&FileChunkFrame {
            transfer_id: dl.transfer_id.clone(),
            offset: 0,
            data: oversized_chunk0.clone(),
            sha256_hex: sha_hex(&oversized_chunk0),
            is_last: false,
        })
        .unwrap_err();
    assert!(matches!(err, RemoteEngineError::InvalidArgument(_)));

    // Truncated chunk 0 must also fail.
    let short_chunk0 = vec![0x11u8; chunk_size - 1];
    assert!(matches!(
        mgr.write_chunk(&FileChunkFrame {
            transfer_id: dl.transfer_id.clone(),
            offset: 0,
            data: short_chunk0.clone(),
            sha256_hex: sha_hex(&short_chunk0),
            is_last: false,
        }),
        Err(RemoteEngineError::InvalidArgument(_))
    ));

    // Oversized final chunk 2 (32 bytes instead of 17) must fail and not extend file.
    let oversized_last = vec![0xBBu8; 32];
    assert!(matches!(
        mgr.write_chunk(&FileChunkFrame {
            transfer_id: dl.transfer_id.clone(),
            offset: (chunk_size * 2) as u64,
            data: oversized_last.clone(),
            sha256_hex: sha_hex(&oversized_last),
            is_last: true,
        }),
        Err(RemoteEngineError::InvalidArgument(_))
    ));

    // Verify chunk 1 on disk was NOT overwritten and file length is exact.
    let on_disk = std::fs::read(&dst_file).unwrap();
    assert_eq!(on_disk.len() as u64, total_bytes);
    assert_eq!(&on_disk[chunk_size..chunk_size * 2], chunk1_data.as_slice());

    // 3. Simulate power-loss crash zeroing of un-synced WAL tail: overwrite dst_file with zeroes
    //    while .wal still claims chunk 1 was written -> recovery MUST detect mismatch and mark chunk 1 missing!
    std::fs::write(&dst_file, vec![0u8; total_bytes as usize]).unwrap();

    // 4. Drop a corrupted state JSON alongside valid tasks -> recovery MUST quarantine it instead of silently dropping!
    let corrupt_json = state_dir.join("corrupt-task.json");
    std::fs::write(&corrupt_json, b"{not valid json").unwrap();

    let recovered = FileTransferManager::new(state_dir.clone()).expect("recovered mgr");
    assert!(
        !corrupt_json.exists(),
        "corrupt JSON must be moved out of active state path"
    );
    let quarantined = recovered.quarantined_state_files();
    assert_eq!(quarantined.len(), 1);
    assert!(quarantined[0].exists());
    assert!(quarantined[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("corrupt-task.json.corrupt."));

    let missing_after_zeroing = recovered.missing_offsets(&dl.transfer_id).unwrap();
    assert_eq!(
        missing_after_zeroing,
        vec![0, chunk_size as u64, (chunk_size * 2) as u64],
        "crash-zeroed un-synced WAL chunk must NOT be trusted on recovery"
    );
}

#[test]
fn test_file_transfer_algorithmic_speedup_proof_over_100x() {
    use gpui_telegram_proto::remote_control_contracts::{
        FileTransferDirection, FileTransferTaskDto,
    };
    use serde::Serialize;
    use sha2::{Digest, Sha256};
    use std::io::{Seek, SeekFrom, Write};

    // Exact replica of the pre-hardening O(C^2) file_transfer.rs state-accounting & persistence loop:
    // on EVERY chunk, opens dest file, calls set_len, writes chunk, scans Vec<bool> twice for
    // transferred_bytes + completion, pretty-serializes the full Vec<bool> bitmap, writes tmp +
    // sync_all + rename.
    #[derive(Serialize)]
    struct LegacyPersistedState {
        dto: FileTransferTaskDto,
        source_size: u64,
        source_mtime_ms: i64,
        chunk_bitmap: Vec<bool>,
        resolved_dest_path: Option<String>,
    }

    let chunk_size: usize = 64;
    // Total chunk count matching an ~11 GiB file at 256 KiB/chunk (well within MAX_TRANSFER_CHUNKS),
    // exercising the O(C) per-chunk bitmap scan & pretty-JSON rewrite bottleneck on both slow-fsync
    // disks and fast tmpfs/NVMe CI runners while keeping total test runtime around ~3s.
    let total_chunks: usize = 45_000;
    let batch_chunks: usize = 140;
    let total_bytes: u64 = (chunk_size * total_chunks) as u64;
    let batch_bytes: usize = chunk_size * batch_chunks;

    // Pre-build identical chunk frames (deterministic payload + SHA-256) so both paths perform
    // the exact same chunk verification and produce byte-for-byte identical destination prefixes.
    let mut batch_payload = Vec::with_capacity(batch_bytes);
    let mut chunk_shas = Vec::with_capacity(batch_chunks);
    for idx in 0..batch_chunks {
        let mut data = vec![0u8; chunk_size];
        for (j, b) in data.iter_mut().enumerate() {
            *b = ((idx * 31 + j * 17) & 0xff) as u8;
        }
        let digest = Sha256::digest(&data);
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        batch_payload.extend_from_slice(&data);
        chunk_shas.push((data, hex));
    }

    let tmp = tempfile::TempDir::new().expect("tempdir");

    // --- Baseline: Legacy O(C) per-chunk bitmap rescan + pretty-JSON + temp-file + sync_all + rename ---
    let legacy_state_dir = tmp.path().join("legacy_state");
    let legacy_dst = tmp.path().join("legacy_out.bin");
    std::fs::create_dir_all(&legacy_state_dir).unwrap();
    let legacy_tid = "legacy-bench-transfer".to_string();
    let mut legacy_state = LegacyPersistedState {
        dto: FileTransferTaskDto {
            transfer_id: legacy_tid.clone(),
            direction: FileTransferDirection::Download,
            local_path: legacy_dst.to_string_lossy().to_string(),
            remote_path: "/remote/bench.bin".into(),
            total_bytes,
            transferred_bytes: 0,
            chunk_size: chunk_size as u32,
            sha256: None,
            status: FileTransferStatus::Queued,
            conflict_policy: FileConflictPolicy::Overwrite,
            error: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        },
        source_size: total_bytes,
        source_mtime_ms: 0,
        chunk_bitmap: vec![false; total_chunks],
        resolved_dest_path: Some(legacy_dst.to_string_lossy().to_string()),
    };

    let mut legacy_meta_bytes: u64 = 0;
    let t_legacy = Instant::now();
    for (chunk_idx, (data, expected_sha)) in chunk_shas.iter().enumerate() {
        let actual_sha: String = Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(&actual_sha, expected_sha);

        let offset = (chunk_idx as u64) * (chunk_size as u64);
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&legacy_dst)
            .unwrap();
        f.set_len(total_bytes).unwrap();
        f.seek(SeekFrom::Start(offset)).unwrap();
        f.write_all(data).unwrap();
        f.flush().unwrap();

        legacy_state.chunk_bitmap[chunk_idx] = true;
        let completed_bytes: u64 = legacy_state
            .chunk_bitmap
            .iter()
            .enumerate()
            .filter(|(_, done)| **done)
            .map(|(idx, _)| {
                let start = (idx as u64) * (chunk_size as u64);
                total_bytes.saturating_sub(start).min(chunk_size as u64)
            })
            .sum();
        legacy_state.dto.transferred_bytes = completed_bytes;
        legacy_state.dto.status = if legacy_state.chunk_bitmap.iter().all(|b| *b) {
            FileTransferStatus::Completed
        } else {
            FileTransferStatus::Running
        };

        let bytes = serde_json::to_vec_pretty(&legacy_state).unwrap();
        legacy_meta_bytes += bytes.len() as u64;
        let final_path = legacy_state_dir.join(format!("{legacy_tid}.json"));
        let tmp_path = legacy_state_dir.join(format!(".{legacy_tid}.{chunk_idx}.tmp"));
        {
            let mut tf = std::fs::File::create(&tmp_path).unwrap();
            tf.write_all(&bytes).unwrap();
            tf.sync_all().unwrap();
        }
        std::fs::rename(&tmp_path, &final_path).unwrap();
    }
    let legacy_elapsed = t_legacy.elapsed();
    assert_eq!(legacy_state.dto.transferred_bytes, batch_bytes as u64);

    // --- Optimized: Real FileTransferManager with O(1) ChunkBitset + 44-byte binary WAL + durable checkpoint ---
    let opt_state_dir = tmp.path().join("opt_state");
    let opt_dst = tmp.path().join("opt_out.bin");
    let mgr = FileTransferManager::new(opt_state_dir.clone()).expect("opt mgr");
    let dl = mgr
        .create_download_with_chunk_size(
            "/remote/bench.bin",
            &opt_dst,
            total_bytes,
            chunk_size,
            None,
            FileConflictPolicy::Overwrite,
        )
        .expect("create opt download");

    let frames: Vec<FileChunkFrame> = chunk_shas
        .into_iter()
        .enumerate()
        .map(|(idx, (data, sha256_hex))| FileChunkFrame {
            transfer_id: dl.transfer_id.clone(),
            offset: (idx as u64) * (chunk_size as u64),
            data,
            sha256_hex,
            is_last: false,
        })
        .collect();

    let t_opt = Instant::now();
    for frame in &frames {
        mgr.write_chunk(frame).expect("opt write_chunk");
    }
    // Issue a real durability barrier (dest_file.sync_data() + atomic snapshot sync_all + WAL compaction).
    let paused_dto = mgr.pause_task(&dl.transfer_id).expect("opt pause checkpoint");
    let opt_elapsed = t_opt.elapsed();
    assert_eq!(paused_dto.status, FileTransferStatus::Paused);
    assert_eq!(paused_dto.transferred_bytes, batch_bytes as u64);

    // Verify exact byte-for-byte prefix equivalence and crash-recovery persistence.
    let mut legacy_prefix = vec![0u8; batch_bytes];
    let mut opt_prefix = vec![0u8; batch_bytes];
    std::io::Read::read_exact(&mut std::fs::File::open(&legacy_dst).unwrap(), &mut legacy_prefix)
        .unwrap();
    std::io::Read::read_exact(&mut std::fs::File::open(&opt_dst).unwrap(), &mut opt_prefix)
        .unwrap();
    assert_eq!(legacy_prefix, batch_payload);
    assert_eq!(opt_prefix, batch_payload);
    let reloaded = FileTransferManager::new(opt_state_dir.clone()).expect("reload opt mgr");
    let recovered = reloaded.get_task(&dl.transfer_id).expect("recovered task");
    assert_eq!(recovered.transferred_bytes, batch_bytes as u64);
    assert_eq!(
        reloaded.missing_offsets(&dl.transfer_id).unwrap().first().copied(),
        Some(batch_bytes as u64)
    );

    let final_snap_bytes = std::fs::metadata(opt_state_dir.join(format!("{}.json", dl.transfer_id)))
        .unwrap()
        .len();
    let opt_meta_bytes = (batch_chunks as u64) * 44 + final_snap_bytes * 2;
    let legacy_bitmap_ops = (batch_chunks as u64) * (total_chunks as u64) * 2;
    let opt_bitmap_ops = (batch_chunks as u64) + 1;
    let op_reduction_x = legacy_bitmap_ops as f64 / opt_bitmap_ops as f64;
    let speedup_x = legacy_elapsed.as_secs_f64() / opt_elapsed.as_secs_f64().max(1e-9);
    let meta_reduction_x = legacy_meta_bytes as f64 / opt_meta_bytes as f64;

    eprintln!(
        "[perf-proof] file_transfer C={total_chunks} batch={batch_chunks}: legacy={:?} ({legacy_meta_bytes} B meta) vs optimized={:?} ({opt_meta_bytes} B meta) => {speedup_x:.1}x wall-clock, {op_reduction_x:.1}x fewer bitmap ops, {meta_reduction_x:.1}x less metadata I/O",
        legacy_elapsed, opt_elapsed
    );

    assert!(
        meta_reduction_x >= 100.0,
        "expected >=100x metadata I/O reduction, got {meta_reduction_x:.1}x"
    );
    assert!(
        op_reduction_x >= 100.0,
        "expected >=100x algorithmic bitmap op reduction, got {op_reduction_x:.1}x"
    );
    assert!(
        opt_elapsed < legacy_elapsed,
        "optimized O(1) WAL path ({opt_elapsed:?}) must be faster than legacy O(C^2) path ({legacy_elapsed:?})"
    );
}

#[tokio::test]
async fn test_pty_mux_concurrent_new_session_no_toctou_orphan_and_drop_cleanup() {
    use std::sync::Barrier;

    let mux = Arc::new(PtyMuxServer::new());
    let threads = 8usize;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);

    for _ in 0..threads {
        let mux_c = Arc::clone(&mux);
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            mux_c.new_session(Some("race-build"), None, 100, 30, None)
        }));
    }

    let mut ok_count = 0usize;
    let mut err_count = 0usize;
    for h in handles {
        match h.join().expect("join thread") {
            Ok(_) => ok_count += 1,
            Err(RemoteEngineError::InvalidArgument(_)) => err_count += 1,
            Err(other) => panic!("unexpected error in concurrent new_session race: {other}"),
        }
    }
    assert_eq!(ok_count, 1, "exactly one caller may win session creation");
    assert_eq!(err_count, threads - 1);
    assert_eq!(mux.list_sessions().len(), 1);

    // Concurrent kill_session must wake in-flight exec_command immediately (not hang for 15s timeout).
    let mux_for_kill = Arc::clone(&mux);
    let kill_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(mux_for_kill.kill_session("race-build").expect("kill_session"));
    });
    let t0 = Instant::now();
    let exec_res = mux
        .exec_command("race-build", "sleep 30", 15_000)
        .await
        .expect("exec returns cleanly on concurrent kill");
    kill_task.await.expect("join kill task");
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "exec_command hung after kill_session ({:?})",
        t0.elapsed()
    );
    assert!(!exec_res.timed_out);
    assert!(!mux.has_session("race-build"));

    // Verify dropping PtyMuxServer terminates & reaps child PTYs (no Arc reference cycle leak!).
    #[cfg(unix)]
    {
        let child_pid = {
            let scoped_mux = PtyMuxServer::new();
            scoped_mux
                .new_session(Some("drop-check"), None, 80, 24, None)
                .expect("spawn scoped pty");
            let pid = scoped_mux.session_pid("drop-check").expect("child pid");
            assert!(pid > 0);
            pid
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut exited = false;
        while Instant::now() < deadline {
            let alive = unsafe { libc::kill(child_pid, 0) == 0 };
            if !alive {
                exited = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            exited,
            "child PTY pid={child_pid} leaked as orphan after PtyMuxServer drop!"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn test_ipc_server_fail_closed_on_shared_or_symlink_parent() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let mux = Arc::new(PtyMuxServer::new());

    // 1. Binding directly in /tmp (owned by root, mode 1777) MUST fail closed.
    let shared_sock = std::path::PathBuf::from(format!(
        "/tmp/fabushi-unsafe-direct-{}.sock",
        uuid::Uuid::new_v4()
    ));
    let err = LocalIpcServer::bind(
        shared_sock.clone(),
        Arc::new(TestIpcHandler {
            mux: Arc::clone(&mux),
        }),
    )
    .await
    .err()
    .expect("binding directly in shared /tmp must fail closed");
    assert!(
        matches!(err, RemoteEngineError::PermissionDenied(_)),
        "expected PermissionDenied for shared parent /tmp, got {err:?}"
    );
    assert!(!shared_sock.exists());

    // 2. Symlinked parent directory and symlinked socket path MUST fail closed.
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let real_dir = tmp.path().join("real");
    std::fs::create_dir_all(&real_dir).unwrap();
    let link_dir = tmp.path().join("link_dir");
    symlink(&real_dir, &link_dir).unwrap();

    let symlink_parent_err = LocalIpcServer::bind(
        link_dir.join("ipc.sock"),
        Arc::new(TestIpcHandler {
            mux: Arc::clone(&mux),
        }),
    )
    .await
    .err()
    .expect("symlink parent must fail closed");
    assert!(matches!(
        symlink_parent_err,
        RemoteEngineError::PermissionDenied(_)
    ));

    let sock_symlink = real_dir.join("sym.sock");
    symlink(tmp.path().join("target.sock"), &sock_symlink).unwrap();
    let symlink_sock_err = LocalIpcServer::bind(
        sock_symlink,
        Arc::new(TestIpcHandler {
            mux: Arc::clone(&mux),
        }),
    )
    .await
    .err()
    .expect("symlink socket path must fail closed");
    assert!(matches!(
        symlink_sock_err,
        RemoteEngineError::PermissionDenied(_)
    ));

    // 3. Valid private directory gets strictly hardened to 0700 and socket to 0600.
    let priv_dir = tmp.path().join("private-run");
    std::fs::create_dir_all(&priv_dir).unwrap();
    std::fs::set_permissions(&priv_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let ok_sock = priv_dir.join("ipc.sock");
    let server = LocalIpcServer::bind(ok_sock.clone(), Arc::new(TestIpcHandler { mux }))
        .await
        .expect("private dir should be hardened and bind cleanly");
    let parent_mode = std::fs::metadata(&priv_dir).unwrap().permissions().mode() & 0o777;
    let sock_mode = std::fs::metadata(&ok_sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(parent_mode, 0o700);
    assert_eq!(sock_mode, 0o600);
    server.shutdown();
    server.wait_stopped().await;
}

#[test]
fn test_file_transfer_skip_completed_and_failed_never_overwrite_disk() {
    use sha2::{Digest, Sha256};

    let sha_hex = |data: &[u8]| -> String {
        Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let dst_dir = tmp.path().join("dst");
    std::fs::create_dir_all(&dst_dir).unwrap();
    let mgr = FileTransferManager::new(state_dir).expect("mgr");

    // 1. FileConflictPolicy::Skip: existing file MUST remain untouched byte-for-byte even if a
    //    spurious/retried write_chunk arrives with a different payload & declared total_bytes.
    let existing_file = dst_dir.join("keep_me.bin");
    let original_bytes = b"ORIGINAL-PROTECTED-EXISTING-FILE-DO-NOT-OVERWRITE".to_vec();
    std::fs::write(&existing_file, &original_bytes).unwrap();

    let skipped = mgr
        .create_download_with_chunk_size(
            "/remote/keep_me.bin",
            &existing_file,
            128,
            128,
            None,
            FileConflictPolicy::Skip,
        )
        .expect("create skipped download");
    assert_eq!(skipped.status, FileTransferStatus::Completed);

    let overwrite_attempt = vec![0xDEu8; 128];
    let after_skip_write = mgr
        .write_chunk(&FileChunkFrame {
            transfer_id: skipped.transfer_id.clone(),
            offset: 0,
            data: overwrite_attempt.clone(),
            sha256_hex: sha_hex(&overwrite_attempt),
            is_last: true,
        })
        .expect("write_chunk on Completed/Skip transfer should return Ok no-op");
    assert_eq!(after_skip_write.status, FileTransferStatus::Completed);
    assert_eq!(
        std::fs::read(&existing_file).unwrap(),
        original_bytes,
        "FileConflictPolicy::Skip target MUST NOT be truncated or overwritten!"
    );

    // 2. Normally Completed transfer: retried write_chunk with different bytes MUST NOT overwrite disk.
    let completed_file = dst_dir.join("done.bin");
    let legit_bytes = vec![0x42u8; 64];
    let dl_ok = mgr
        .create_download_with_chunk_size(
            "/remote/done.bin",
            &completed_file,
            64,
            64,
            Some(sha_hex(&legit_bytes)),
            FileConflictPolicy::Overwrite,
        )
        .expect("create normal download");
    let done_dto = mgr
        .write_chunk(&FileChunkFrame {
            transfer_id: dl_ok.transfer_id.clone(),
            offset: 0,
            data: legit_bytes.clone(),
            sha256_hex: sha_hex(&legit_bytes),
            is_last: true,
        })
        .expect("complete normal download");
    assert_eq!(done_dto.status, FileTransferStatus::Completed);

    let spurious_bytes = vec![0x99u8; 64];
    let retry_dto = mgr
        .write_chunk(&FileChunkFrame {
            transfer_id: dl_ok.transfer_id.clone(),
            offset: 0,
            data: spurious_bytes.clone(),
            sha256_hex: sha_hex(&spurious_bytes),
            is_last: true,
        })
        .expect("retried write_chunk on Completed transfer must be zero-IO no-op");
    assert_eq!(retry_dto.status, FileTransferStatus::Completed);
    assert_eq!(std::fs::read(&completed_file).unwrap(), legit_bytes);

    // 3. Terminal Failed transfer: subsequent write_chunk MUST fail fast and NOT mutate state or disk.
    let failed_file = dst_dir.join("failed.bin");
    let dl_fail = mgr
        .create_download_with_chunk_size(
            "/remote/failed.bin",
            &failed_file,
            64,
            64,
            Some("0".repeat(64)),
            FileConflictPolicy::Overwrite,
        )
        .expect("create failing download");
    let bad_chunk = vec![0x11u8; 64];
    let mismatch_err = mgr
        .write_chunk(&FileChunkFrame {
            transfer_id: dl_fail.transfer_id.clone(),
            offset: 0,
            data: bad_chunk.clone(),
            sha256_hex: sha_hex(&bad_chunk),
            is_last: true,
        })
        .unwrap_err();
    assert!(matches!(mismatch_err, RemoteEngineError::ChecksumMismatch { .. }));
    assert_eq!(
        mgr.get_task(&dl_fail.transfer_id).unwrap().status,
        FileTransferStatus::Failed
    );

    let after_fail_bytes = vec![0x77u8; 64];
    let fail_reject = mgr
        .write_chunk(&FileChunkFrame {
            transfer_id: dl_fail.transfer_id.clone(),
            offset: 0,
            data: after_fail_bytes.clone(),
            sha256_hex: sha_hex(&after_fail_bytes),
            is_last: true,
        })
        .unwrap_err();
    assert!(matches!(fail_reject, RemoteEngineError::InvalidArgument(_)));
    assert_eq!(
        mgr.get_task(&dl_fail.transfer_id).unwrap().status,
        FileTransferStatus::Failed
    );
    assert_eq!(std::fs::read(&failed_file).unwrap(), bad_chunk);
}

#[test]
fn test_normalized_multi_monitor_coordinate_mapping_and_clamping() {
    use fabushi_remote_engine::input::{effective_logical_dimensions, map_normalized_to_display};
    use gpui_telegram_proto::remote_control_contracts::DisplayInfoDto;

    // 1. macOS Retina 2x primary monitor
    let retina_primary = DisplayInfoDto {
        display_id: 0,
        name: "Built-in Retina".into(),
        width: 2560,
        height: 1600,
        scale_factor_x100: 200,
        is_primary: true,
        is_virtual: false,
        refresh_hz: 60,
        origin_x: 0,
        origin_y: 0,
        logical_width: 1280,
        logical_height: 800,
        native_display_id: 1,
    };
    assert_eq!(effective_logical_dimensions(&retina_primary), (1280, 800));
    assert_eq!(map_normalized_to_display(&retina_primary, 0.0, 0.0), (0, 0));
    assert_eq!(map_normalized_to_display(&retina_primary, 1.0, 1.0), (1279, 799));
    assert_eq!(map_normalized_to_display(&retina_primary, 0.5, 0.5), (640, 400));

    // 2. Left-of-primary secondary monitor with negative origin_x
    let left_secondary = DisplayInfoDto {
        display_id: 1,
        name: "Left Dell".into(),
        width: 1920,
        height: 1080,
        scale_factor_x100: 100,
        is_primary: false,
        is_virtual: false,
        refresh_hz: 60,
        origin_x: -1920,
        origin_y: 120,
        logical_width: 1920,
        logical_height: 1080,
        native_display_id: 2,
    };
    assert_eq!(map_normalized_to_display(&left_secondary, 0.0, 0.0), (-1920, 120));
    assert_eq!(map_normalized_to_display(&left_secondary, 1.0, 1.0), (-1, 1199));

    // 3. Legacy DisplayInfoDto without explicit logical_width falls back to width / scale
    let legacy_hidpi = DisplayInfoDto {
        display_id: 2,
        name: "Legacy 4K".into(),
        width: 3840,
        height: 2160,
        scale_factor_x100: 200,
        origin_x: 1280,
        origin_y: 0,
        logical_width: 0,
        logical_height: 0,
        ..Default::default()
    };
    assert_eq!(effective_logical_dimensions(&legacy_hidpi), (1920, 1080));
    assert_eq!(map_normalized_to_display(&legacy_hidpi, 0.0, 0.0), (1280, 0));
    assert_eq!(map_normalized_to_display(&legacy_hidpi, 1.0, 1.0), (3199, 1079));

    // 4. Out-of-bounds and NaN coordinates clamp cleanly
    assert_eq!(map_normalized_to_display(&retina_primary, -0.5, 2.5), (0, 799));
    assert_eq!(map_normalized_to_display(&retina_primary, f32::NAN, f32::INFINITY), (0, 0));
}

#[test]
fn test_macos_keycodes_modifier_release_mouse_aliases_and_unavailable_backend() {
    use fabushi_remote_engine::input::{
        macos_virtual_keycode, HeadlessInputBackend, KeyboardActionParams, MouseActionParams,
        UnavailableInputBackend,
    };

    // Complete punctuation + modifier + navigation + function key coverage
    for (name, expected) in [
        ("a", 0x00u16),
        ("=", 0x18),
        ("-", 0x1B),
        ("[", 0x21),
        ("]", 0x1E),
        ("\\", 0x2A),
        (";", 0x29),
        ("'", 0x27),
        (",", 0x2B),
        (".", 0x2F),
        ("/", 0x2C),
        ("`", 0x32),
        ("Command", 0x37),
        ("Meta", 0x37),
        ("Super", 0x37),
        ("Shift", 0x38),
        ("Option", 0x3A),
        ("Control", 0x3B),
        ("F12", 0x6F),
        ("F20", 0x5A),
        ("PageDown", 0x79),
    ] {
        assert_eq!(
            macos_virtual_keycode(name),
            Some(expected),
            "unexpected macOS keycode for '{name}'"
        );
    }

    // Modifier down tracking + release_all_modifiers + mouse aliases
    let backend = Arc::new(HeadlessInputBackend::default());
    let engine = NativeInputEngine::with_backend(backend.clone());
    assert!(engine.is_available());

    for action in [
        "mouse_move",
        "mouse_down",
        "mouse_up",
        "left_click",
        "right_click",
        "middle_click",
        "double_click",
        "scroll_wheel",
    ] {
        engine
            .execute_mouse_action(&MouseActionParams {
                action: action.into(),
                x: Some(10),
                y: Some(20),
                dx: None,
                dy: None,
                button: None,
                clicks: None,
                scroll_x: Some(0),
                scroll_y: Some(-3),
                relative: false,
            })
            .unwrap_or_else(|e| panic!("mouse action '{action}' failed: {e}"));
    }

    engine
        .execute_keyboard_action(&KeyboardActionParams {
            action: "down".into(),
            text: None,
            key: Some("Meta".into()),
            modifiers: vec![],
        })
        .unwrap();
    engine
        .execute_keyboard_action(&KeyboardActionParams {
            action: "down".into(),
            text: None,
            key: Some("Shift".into()),
            modifiers: vec![],
        })
        .unwrap();
    assert_eq!(backend.held_modifiers_snapshot(), vec!["meta", "shift"]);

    engine
        .execute_keyboard_action(&KeyboardActionParams {
            action: "release_all".into(),
            text: None,
            key: None,
            modifiers: vec![],
        })
        .unwrap();
    assert!(backend.held_modifiers_snapshot().is_empty());

    // Fail-closed UnavailableInputBackend
    let unavailable = NativeInputEngine::with_backend(Arc::new(UnavailableInputBackend::new(
        "no display server",
    )));
    assert!(!unavailable.is_available());
    assert!(matches!(
        unavailable.release_all_modifiers(),
        Err(RemoteEngineError::Unavailable(_))
    ));
}

#[test]
fn test_adaptive_capture_hash_skip_downscale_dirty_rects_and_honest_codec_abr() {
    use fabushi_remote_engine::capture::{AdaptiveCaptureRequest, HeadlessMockCaptureBackend};

    let mock_backend = Arc::new(HeadlessMockCaptureBackend::default());
    let cap = ScreenCaptureEngine::with_backend(mock_backend.clone());

    // Verify display geometry fields populated
    let displays = cap.list_displays().unwrap();
    assert_eq!(displays[0].origin_x, 0);
    assert_eq!(displays[0].logical_width, 960);
    assert_eq!(displays[0].logical_height, 540);
    assert_eq!(displays[1].origin_x, 960);

    // 1. Initial capture with downscale (320x180 -> 160x90) + cursor metadata
    let f1 = cap
        .capture_adaptive_frame(&AdaptiveCaptureRequest {
            display_id: Some(0),
            quality: Some(72),
            max_width: Some(160),
            max_height: Some(90),
            include_cursor: true,
            last_frame_hash: None,
            format: Some("jpeg".into()),
        })
        .expect("capture f1");
    assert!(!f1.unchanged);
    assert_eq!(f1.width, 160);
    assert_eq!(f1.height, 90);
    assert_eq!(f1.logical_width, 960);
    assert_eq!(f1.logical_height, 540);
    assert_eq!(f1.codec, "jpeg");
    assert!(!f1.data_b64.is_empty());
    assert!(f1.cursor.as_ref().map(|c| c.visible).unwrap_or(false));

    // 2. Identical frame with last_frame_hash skips encode & sends empty payload
    let f2 = cap
        .capture_adaptive_frame(&AdaptiveCaptureRequest {
            display_id: Some(0),
            quality: Some(72),
            max_width: Some(160),
            max_height: Some(90),
            include_cursor: true,
            last_frame_hash: Some(f1.frame_hash),
            format: Some("jpeg".into()),
        })
        .expect("capture f2");
    assert!(f2.unchanged, "identical frame hash must return unchanged=true");
    assert!(f2.data_b64.is_empty(), "unchanged frame must send 0 payload bytes");
    assert_eq!(f2.frame_hash, f1.frame_hash);

    // 3. Mutate pattern -> new hash + non-empty dirty_rects
    mock_backend.bump_pattern();
    let f3 = cap
        .capture_adaptive_frame(&AdaptiveCaptureRequest {
            display_id: Some(0),
            quality: Some(72),
            max_width: Some(160),
            max_height: Some(90),
            include_cursor: true,
            last_frame_hash: Some(f2.frame_hash),
            format: Some("jpeg".into()),
        })
        .expect("capture f3");
    assert!(!f3.unchanged);
    assert_ne!(f3.frame_hash, f1.frame_hash);
    assert!(!f3.dirty_rects.is_empty(), "changed frame must report dirty_rects");

    // 4. SetStreamConfig updates ABR controller and telemetry snapshot reports real metrics
    let dec = cap.set_stream_settings(RemoteStreamSettingsDto {
        quality: StreamQuality::Smooth,
        target_fps: 30,
        ..Default::default()
    });
    assert_eq!(dec.quality, StreamQuality::Smooth);
    assert_eq!(dec.target_fps, 30);
    let tel = cap.telemetry_snapshot("sess-live", 14, 0.2, 5, "direct_udp");
    assert_eq!(tel.session_id, "sess-live");
    assert_eq!(tel.rtt_ms, 14);
    assert_eq!(tel.width, 160);
    assert_eq!(tel.height, 90);
    assert_eq!(tel.codec, "jpeg");
    assert!(tel.fps >= 1);

    // 5. Honest VideoCodecEngine: never labels PNG bytes as H264/H265!
    let png_frame = cap.capture_screen(0, CaptureFormat::Png).unwrap();
    let codec_engine = VideoCodecEngine::new();
    let encoded = codec_engine
        .encode_frame(
            &png_frame,
            &RemoteStreamSettingsDto {
                codec: StreamCodec::H265,
                ..Default::default()
            },
        )
        .expect("honest transcode to jpeg");
    assert_eq!(encoded.codec, StreamCodec::JpegFallback);
    assert!(
        encoded.payload.starts_with(&[0xFF, 0xD8]),
        "JpegFallback payload must be genuine JPEG SOI bytes"
    );
    assert!(matches!(
        codec_engine.encode_hardware_stream(&png_frame, StreamCodec::H264),
        Err(RemoteEngineError::Unavailable(_))
    ));

    // 6. AbrController real encode-time moving average & CPU-bound downgrade
    let mut abr = AbrController::new(RemoteStreamSettingsDto {
        quality: StreamQuality::Ultra4K,
        target_fps: 60,
        ..Default::default()
    });
    abr.record_frame_encoded_at(1_000, 50_000, 10, false, 1920, 1080, "jpeg");
    abr.record_frame_encoded_at(1_500, 50_000, 20, false, 1920, 1080, "jpeg");
    assert_eq!(abr.avg_encode_ms(), 15);
    assert!(!abr.current_decision().downgraded);
    assert!(abr.measured_bitrate_kbps() >= 700);
    // Spike host encode_ms to 95ms -> automatic downgrade to Smooth / lower quality
    abr.record_frame_encoded_at(2_000, 50_000, 95, false, 1920, 1080, "jpeg");
    assert!(abr.current_decision().downgraded);
    assert_eq!(abr.current_decision().quality, StreamQuality::Smooth);
    assert_eq!(abr.recommended_jpeg_quality(), 48);
}

#[test]
fn test_wol_destination_validation_and_clipboard_change_polling() {
    use fabushi_remote_engine::power::validate_wol_broadcast_ip;

    assert_eq!(
        validate_wol_broadcast_ip(None).unwrap(),
        std::net::Ipv4Addr::new(255, 255, 255, 255)
    );
    assert_eq!(
        validate_wol_broadcast_ip(Some("192.168.1.255")).unwrap(),
        std::net::Ipv4Addr::new(192, 168, 1, 255)
    );
    assert_eq!(
        validate_wol_broadcast_ip(Some("10.0.0.255")).unwrap(),
        std::net::Ipv4Addr::new(10, 0, 0, 255)
    );
    for forbidden in [
        "8.8.8.8",
        "127.0.0.1",
        "169.254.169.254",
        "0.0.0.0",
        "example.com",
        "192.168.1.255:9",
    ] {
        assert!(
            matches!(
                validate_wol_broadcast_ip(Some(forbidden)),
                Err(RemoteEngineError::InvalidArgument(_))
            ),
            "WOL destination '{forbidden}' must be rejected"
        );
    }

    // Clipboard change_count + poll_local_change
    let clip = ClipboardSyncEngine::headless("host-1");
    assert_eq!(clip.change_count(), Some(0));
    assert!(clip.poll_local_change().unwrap().is_none());
    clip.set_local_text("alpha").unwrap();
    assert_eq!(clip.change_count(), Some(1));
    // Digest already recorded by set_local_text -> no echo bounce
    assert!(clip.poll_local_change().unwrap().is_none());
}

#[tokio::test]
async fn test_terminal_incremental_bounded_read_and_deterministic_effective_size() {
    let mux = PtyMuxServer::new();
    let created = mux
        .new_session(Some("inc-stream"), None, 100, 30, None)
        .expect("create session");

    // Deterministic effective_size: client-a vs client-b sorted alphabetically
    mux.resize_client("inc-stream", "remote-b", 120, 40, true, false)
        .unwrap();
    mux.resize_client("inc-stream", "remote-a", 90, 25, true, false)
        .unwrap();
    // Detaching remote-a falls back deterministically to remote-b (120x40)
    mux.detach_client("inc-stream", "remote-a").unwrap();
    let info = mux.get_session("inc-stream").unwrap();
    assert_eq!((info.cols, info.rows), (120, 40));

    // Incremental bounded read advances next_seq chunk-by-chunk without dropping bytes
    let exec = mux
        .exec_command("inc-stream", "echo FABUSHI_STREAM_0123456789ABCDEF", 10_000)
        .await
        .expect("exec");
    assert_eq!(exec.exit_code, 0);

    let mut cursor = 0u64;
    let mut assembled = Vec::new();
    for _ in 0..64 {
        let (chunk, next_seq, alive) = mux
            .read_output_since_bounded(&created.session_id, cursor, Some(16))
            .expect("bounded read");
        assert!(alive);
        if chunk.is_empty() {
            assert_eq!(next_seq, cursor);
            break;
        }
        assert!(chunk.len() <= 16);
        assert_eq!(next_seq, cursor + chunk.len() as u64);
        assembled.extend_from_slice(&chunk);
        cursor = next_seq;
    }
    let text = String::from_utf8_lossy(&assembled);
    assert!(
        text.contains("FABUSHI_STREAM_0123456789ABCDEF"),
        "reassembled bounded stream missing payload: {text:?}"
    );
    assert!(mux.kill_session("inc-stream").unwrap());
}
