use gpui_telegram_desktop::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use gpui_telegram_desktop::views::call_overlay::{
    CallOverlay, GroupCallParticipantTile, TalkModeState,
};
use gpui_telegram_webrtc::{
    compute_sdp_pair_emoji_fingerprint, sha256_digest, CallsEmojiFingerprint,
};
use std::path::PathBuf;

#[test]
fn test_call_overlay_incoming_accept_and_decline_lifecycle() {
    let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
    let mut ov = CallOverlay::new_incoming("Alice".into(), true, None, pal, "en");
    assert!(ov.is_incoming_ringing);
    assert!(ov.incoming_is_video);
    assert!(ov.is_camera_on);
    assert!(!ov.is_connected);
    assert!(!ov.available_outputs.is_empty());

    ov.accept_incoming();
    assert!(ov.pending_accept);
    assert!(!ov.is_incoming_ringing);
    assert_eq!(ov.state, TalkModeState::Connecting);
    assert!(!ov.should_close);

    let mut ov2 = CallOverlay::new_incoming("Bob".into(), false, None, pal, "en");
    ov2.decline_incoming();
    assert!(ov2.pending_decline);
    assert!(!ov2.is_incoming_ringing);
    assert!(ov2.should_close);
}

#[test]
fn test_call_overlay_controls_pending_flags_duration_and_rating() {
    let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
    let mut ov = CallOverlay::new_live("Charlie".into(), None, None, pal, "en");
    assert!(ov.available_outputs.is_empty());
    assert!(ov.e2ee_emojis.is_empty());

    ov.toggle_mute();
    assert_eq!(ov.pending_mute_change, Some(true));
    assert_eq!(ov.state, TalkModeState::Muted);

    ov.toggle_mute();
    assert_eq!(ov.pending_mute_change, Some(false));
    assert_eq!(ov.state, TalkModeState::Listening);

    ov.toggle_camera();
    assert_eq!(ov.pending_camera_change, Some(true));
    assert!(ov.is_camera_on);

    ov.toggle_screen_share();
    assert_eq!(ov.pending_screen_share_change, Some(true));
    assert!(ov.is_screen_sharing);

    ov.toggle_speaker();
    assert_eq!(ov.pending_speaker_change, Some(false));
    assert!(!ov.is_speaker_on);

    ov.cycle_audio_output();
    assert!(!ov.available_outputs.is_empty());
    assert!(ov.pending_output_device_change.is_some());

    // Duration only ticks once connected
    ov.tick_duration();
    assert_eq!(ov.duration_secs, 0);
    ov.is_connected = true;
    ov.tick_duration();
    ov.tick_duration();
    assert_eq!(ov.duration_secs, 2);

    // Hangup with duration > 0 opens post-call rating prompt
    ov.hangup();
    assert!(ov.pending_hangup);
    assert!(ov.show_rate_call);
    assert!(!ov.should_close);

    ov.submit_rating(5);
    assert_eq!(ov.take_rating_submission(), Some(5));
    assert!(ov.should_close);
}

#[test]
fn test_group_call_sfu_overlay_participants_raise_hand_and_admin_mute() {
    let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
    let mut ov = CallOverlay::new_group_call(
        404,
        "room_404".into(),
        "Engineering Standup".into(),
        true,
        pal,
        "en",
    );
    assert!(ov.is_group_call_grid);
    assert_eq!(ov.group_chat_id, Some(404));
    assert!(ov.can_manage_group_call);

    let tiles = vec![
        GroupCallParticipantTile {
            user_id: 1,
            display_name: "Alice".into(),
            initials: "A".into(),
            avatar_color: 0x2AABEE,
            is_self: true,
            muted: false,
            hand_raised: false,
            screen_sharing: false,
            video_enabled: true,
            is_speaking: true,
            audio_level: 0.9,
        },
        GroupCallParticipantTile {
            user_id: 2,
            display_name: "Bob".into(),
            initials: "B".into(),
            avatar_color: 0x9B59B6,
            is_self: false,
            muted: true,
            hand_raised: true,
            screen_sharing: true,
            video_enabled: false,
            is_speaking: false,
            audio_level: 0.0,
        },
    ];
    ov.sync_group_participants("room_404_live".into(), tiles, 1);
    assert!(ov.is_connected);
    assert_eq!(ov.group_room_id.as_deref(), Some("room_404_live"));
    assert_eq!(ov.group_participants.len(), 2);
    assert_eq!(ov.active_screen_sharer_name.as_deref(), Some("Bob"));
    assert_eq!(ov.state, TalkModeState::Speaking);

    ov.toggle_raise_hand();
    assert!(ov.is_hand_raised);
    assert_eq!(ov.pending_raise_hand_change, Some(true));

    ov.request_mute_participant(2, false);
    assert_eq!(ov.pending_mute_participant, Some((2, false)));

    // Group hangup closes directly (no 1:1 rating modal)
    ov.tick_duration();
    assert_eq!(ov.duration_secs, 1);
    ov.hangup();
    assert!(ov.pending_hangup);
    assert!(ov.should_close);
    assert!(!ov.show_rate_call);
}

#[test]
fn test_call_overlay_uses_333_emoji_fingerprint_and_purity_gates() {
    let ov = CallOverlay::new("Alice Smith".into());
    let expected =
        CallsEmojiFingerprint::from_sha256(sha256_digest(b"Alice Smith")).as_emoji_string();
    assert_eq!(ov.e2ee_emojis, expected);
    assert_eq!(ov.e2ee_emojis.split_whitespace().count(), 4);

    let sdp_a = "v=0\r\na=fingerprint:sha-256 AA:BB:CC:DD\r\n";
    let sdp_b = "v=0\r\na=fingerprint:sha-256 11:22:33:44\r\n";
    let fp1 = compute_sdp_pair_emoji_fingerprint(sdp_a, sdp_b);
    let fp2 = compute_sdp_pair_emoji_fingerprint(sdp_b, sdp_a);
    assert_eq!(fp1.as_emoji_string(), fp2.as_emoji_string());

    // Static self-audit matching T1/T2 call purity gates
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let engine_rs = std::fs::read_to_string(
        manifest_dir.join("../gpui_telegram_webrtc/src/calls/engine.rs"),
    )
    .expect("read engine.rs");
    let shell_rtc_rs = std::fs::read_to_string(
        manifest_dir.join("src/views/app_shell/shell_calls_rtc.rs"),
    )
    .expect("read shell_calls_rtc.rs");

    let loopback_lit = format!("{}.{}.{}.{}", 127, 0, 0, 1);
    let mock_lit = format!("{}{}", "Mock", "Loopback");
    let fake_voice_lit = format!("[{} ", "Voice");
    let google_stun_lit = format!("stun.l.{}.{}", "google", "com");

    assert!(!engine_rs.contains(&loopback_lit), "engine.rs must not contain loopback IP");
    assert!(!engine_rs.contains(&google_stun_lit), "engine.rs must not contain external STUN");
    assert!(!shell_rtc_rs.contains(&mock_lit), "shell_calls_rtc.rs must not use loopback mock");
    assert!(!shell_rtc_rs.contains(&fake_voice_lit), "shell_calls_rtc.rs must not emit fake voice labels");
}
