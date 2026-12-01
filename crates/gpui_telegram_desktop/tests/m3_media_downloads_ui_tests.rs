use gpui_telegram_client::net::HistoricalMessage;
use gpui_telegram_desktop::views::app_shell::shell_truth::decode_historical_content;
use gpui_telegram_desktop::views::drawer::downloads_manager::{
    allocate_unique_download_path, resolve_default_downloads_dir, sanitize_download_filename,
    DownloadsManagerView, ManagedTransferItem, ManagedTransferStatus, TransferDirection,
};
use gpui_telegram_desktop::views::media_viewer::{MediaViewer, MediaViewerItem};
use gpui_telegram_desktop::views::stage::audio_player_bar::{
    AudioBarTrack, AudioPlayerBarAction, GlobalAudioPlayerBar,
};
use gpui_telegram_desktop::views::stage::cards::models::MessageContent;
use gpui_telegram_media::build_minimal_mp4_container;

fn make_historical_msg(id: u64, text: &str, content_json: serde_json::Value) -> HistoricalMessage {
    HistoricalMessage {
        message_id: id,
        sender_id: 42,
        text: text.to_string(),
        content: Some(content_json),
        date: Some(1_700_000_000_000),
        is_outgoing: Some(false),
        ..Default::default()
    }
}

#[test]
fn historical_decode_preserves_real_voice_file_id_and_video_note() {
    let voice_hm = make_historical_msg(
        777,
        "Voice message",
        serde_json::json!({
            "type": "Voice",
            "data": {
                "file_id": "file_real_voice_abc123",
                "duration_seconds": 19,
                "waveform": [5, 10, 15, 20, 25, 30]
            }
        }),
    );
    match decode_historical_content(&voice_hm) {
        MessageContent::Voice {
            file_id,
            duration_secs,
            waveform_5bit,
            ..
        } => {
            assert_eq!(file_id.as_deref(), Some("file_real_voice_abc123"));
            assert_ne!(file_id.as_deref(), Some("voice_777"));
            assert_eq!(duration_secs, 19);
            assert_eq!(waveform_5bit, vec![5, 10, 15, 20, 25, 30]);
        }
        other => panic!("expected Voice content, got {other:?}"),
    }

    let vn_hm = make_historical_msg(
        778,
        "Video note",
        serde_json::json!({
            "type": "VideoNote",
            "data": {
                "file_id": "file_round_vn_99",
                "duration_seconds": 12,
                "diameter": 240
            }
        }),
    );
    match decode_historical_content(&vn_hm) {
        MessageContent::VideoNote {
            file_id,
            url,
            duration_secs,
            diameter,
            is_muted,
            ..
        } => {
            assert_eq!(file_id.as_deref(), Some("file_round_vn_99"));
            assert_eq!(url, "file_round_vn_99");
            assert_eq!(duration_secs, 12);
            assert_eq!(diameter, 240);
            assert!(is_muted);
        }
        other => panic!("expected VideoNote content, got {other:?}"),
    }
}

#[test]
fn media_viewer_video_playback_controls_actions_and_pip_roundtrip() {
    let item = MediaViewerItem {
        id: 4242,
        url: "file_demo_clip_4242".to_string(),
        is_video: true,
        caption: Some("Demo Clip".to_string()),
        sender_name: "Alice".to_string(),
        date: "14:20".to_string(),
        duration_secs: Some(2),
    };
    let mut viewer = MediaViewer::from_gallery(vec![item], 0);
    let mp4 = build_minimal_mp4_container(480, 270, 2000);
    assert!(viewer.load_video_bytes(&mp4));
    assert!(viewer.current_video_frame.is_some());
    assert_eq!(viewer.video_duration_ms, 2000);

    // Play, tick, seek, speed cycle, mute
    viewer.toggle_play();
    assert!(viewer.is_playing);
    viewer.tick_video_frame(500);
    assert!(viewer.video_position_ms >= 450);

    viewer.seek_video_ratio(0.5);
    assert!((viewer.video_position_ms - 1000).abs() <= 100);

    viewer.cycle_video_speed();
    assert!((viewer.video_speed - 1.5).abs() < 0.01);
    viewer.cycle_video_speed();
    assert!((viewer.video_speed - 2.0).abs() < 0.01);
    viewer.cycle_video_speed();
    assert!((viewer.video_speed - 1.0).abs() < 0.01);

    assert!(!viewer.video_muted);
    viewer.toggle_video_mute();
    assert!(viewer.video_muted);

    // SaveDownload must NOT emit fake "Saved" notice prematurely
    viewer.request_save_download();
    assert_eq!(
        viewer.pending_download_url.as_deref(),
        Some("file_demo_clip_4242")
    );
    assert!(
        viewer.saved_notice.is_none(),
        "must not show fake Saved pill before real download finishes"
    );

    // Forward carries real msg.id (4242), Edit & Copy set pending outputs
    viewer.request_forward();
    assert_eq!(viewer.pending_forward_item_id, Some(4242));
    viewer.request_open_editor();
    assert!(viewer.open_editor_requested);
    viewer.request_copy_media();
    assert_eq!(
        viewer.pending_copy_url.as_deref(),
        Some("file_demo_clip_4242")
    );

    // Picture-in-Picture handoff & enlarge roundtrip
    assert!(viewer.request_pip());
    assert!(viewer.should_close);
    let mut pip = viewer.pending_pip_request.take().expect("PiP state emitted");
    assert_eq!(pip.item.id, 4242);
    assert_eq!(pip.pip_geometry.width, 320);
    assert_eq!(pip.pip_geometry.height, 180);
    assert!(pip.pip_geometry.is_active);
    let pos_before = pip.position_ms;
    pip.tick_frame(200);
    assert!(pip.position_ms >= pos_before);

    let restored = MediaViewer::from_pip_state(pip);
    assert_eq!(restored.current_item().map(|i| i.id), Some(4242));
    assert!(restored.video_position_ms >= pos_before);
}

#[test]
fn global_audio_player_bar_playlist_speed_jump_and_close() {
    let mut bar = GlobalAudioPlayerBar::new();
    let tracks = vec![
        AudioBarTrack {
            msg_id: 101,
            chat_id: 5001,
            file_id: "fid_v1".to_string(),
            title: "Alice · Voice".to_string(),
            performer: "10:00".to_string(),
            duration_ms: 15_000,
            is_voice: true,
            waveform_5bit: vec![1, 2, 3],
        },
        AudioBarTrack {
            msg_id: 102,
            chat_id: 5001,
            file_id: "fid_v2".to_string(),
            title: "Bob · Voice".to_string(),
            performer: "10:02".to_string(),
            duration_ms: 25_000,
            is_voice: true,
            waveform_5bit: vec![4, 5, 6],
        },
    ];
    bar.set_playlist(tracks, 0);
    assert!(bar.is_visible);
    assert_eq!(bar.panel_model.items.len(), 2);
    assert_eq!(bar.current_track().unwrap().msg_id, 101);

    assert_eq!(bar.next_track().unwrap().msg_id, 102);
    assert!(bar.next_track().is_none());
    assert_eq!(bar.prev_track().unwrap().msg_id, 101);
    assert!(bar.prev_track().is_none());

    assert!((bar.cycle_speed() - 1.5).abs() < 0.01);
    assert!((bar.cycle_speed() - 2.0).abs() < 0.01);
    assert!((bar.cycle_speed() - 1.0).abs() < 0.01);

    bar.sync_progress(7_500, 15_000, true);
    assert_eq!(bar.position_ms, 7_500);
    assert!(bar.is_playing);

    let jump = bar.emit_jump_to_source().expect("jump action");
    assert_eq!(
        jump,
        AudioPlayerBarAction::JumpToSource {
            chat_id: 5001,
            msg_id: 101
        }
    );
    assert_eq!(bar.take_action(), Some(jump));

    bar.close();
    assert!(!bar.is_visible);
    assert!(!bar.is_playing);
}

#[test]
fn downloads_manager_filename_safety_unique_path_and_history_persistence() {
    // 1. Path traversal & illegal char sanitization
    let s1 = sanitize_download_filename("../../etc/passwd");
    assert!(!s1.contains(".."));
    assert!(!s1.contains('/'));
    assert!(!s1.contains('\\'));
    assert_eq!(s1, "passwd");

    let s2 = sanitize_download_filename("..\\..\\windows\\system32\\cmd.exe");
    assert_eq!(s2, "cmd.exe");
    assert_eq!(sanitize_download_filename(".."), "download.bin");
    assert_eq!(sanitize_download_filename(""), "download.bin");

    // 2. Non-clobbering unique allocation
    let tmp_dir = std::env::temp_dir().join(format!(
        "gpui_tg_m3_dl_test_{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&tmp_dir).expect("create temp test dir");
    let p0 = allocate_unique_download_path(&tmp_dir, "report.pdf");
    assert_eq!(p0.file_name().unwrap(), "report.pdf");
    std::fs::write(&p0, b"first").unwrap();

    let p1 = allocate_unique_download_path(&tmp_dir, "report.pdf");
    assert_eq!(p1.file_name().unwrap(), "report (1).pdf");
    std::fs::write(&p1, b"second").unwrap();

    let p2 = allocate_unique_download_path(&tmp_dir, "report.pdf");
    assert_eq!(p2.file_name().unwrap(), "report (2).pdf");

    // 3. Default downloads dir resolution
    let dl_dir = resolve_default_downloads_dir(&tmp_dir);
    assert!(dl_dir.is_dir());

    // 4. Transfer lifecycle, clear_completed, and JSON history roundtrip
    let hist_path = tmp_dir.join("downloads_history_v1.json");
    let mut dm = DownloadsManagerView::new();
    dm.load_history(hist_path.clone());
    dm.upsert_transfer(ManagedTransferItem {
        transfer_id: "dl_1".to_string(),
        direction: TransferDirection::Download,
        file_id: "fid_1".to_string(),
        file_name: "archive.zip".to_string(),
        mime_type: "application/zip".to_string(),
        transferred_bytes: 512,
        total_bytes: 1024,
        speed_bytes_per_sec: 256,
        status: ManagedTransferStatus::Active,
        local_path: Some(p0.clone()),
        chat_id: Some(1),
        message_id: Some(10),
        error: None,
        updated_at_ms: 100,
    });
    dm.upsert_transfer(ManagedTransferItem {
        transfer_id: "up_1".to_string(),
        direction: TransferDirection::Upload,
        file_id: "fid_2".to_string(),
        file_name: "video.mp4".to_string(),
        mime_type: "video/mp4".to_string(),
        transferred_bytes: 2048,
        total_bytes: 2048,
        speed_bytes_per_sec: 0,
        status: ManagedTransferStatus::Completed,
        local_path: Some(p1.clone()),
        chat_id: Some(1),
        message_id: Some(11),
        error: None,
        updated_at_ms: 200,
    });
    assert_eq!(dm.active_count(), 1);
    assert_eq!(dm.total_speed_bytes_per_sec(), 256);
    dm.save_history().expect("save history");

    // Reloading persisted history pauses any interrupted Active transfers
    let mut dm2 = DownloadsManagerView::new();
    dm2.load_history(hist_path);
    assert_eq!(dm2.items.len(), 2);
    let reloaded_dl = dm2.items.iter().find(|i| i.transfer_id == "dl_1").unwrap();
    assert_eq!(reloaded_dl.status, ManagedTransferStatus::Paused);

    dm2.clear_completed();
    assert_eq!(dm2.items.len(), 1);
    assert_eq!(dm2.items[0].transfer_id, "dl_1");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
