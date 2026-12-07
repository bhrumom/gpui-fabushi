//! Regression tests for v2.6.2 file attachment delivery, Document/Audio captions,
//! voice recording UX & waveform decoding, and zero-duplicate voice bubble reconciliation.

use std::collections::HashSet;

use gpui_telegram_agent::hermes::security::SecurityEngine;
use gpui_telegram_client::net::HistoricalMessage;
use gpui_telegram_desktop::views::app_shell::shell_bot_browser::{
    LocalTurnAttachment, default_attachment_prompt, format_prompt_with_staged_attachments,
    sanitize_attachment_filename, stage_local_attachments_for_workspace,
};
use gpui_telegram_desktop::views::app_shell::shell_state::reconcile_stage_message_list;
use gpui_telegram_desktop::views::app_shell::shell_truth::{
    apply_authoritative_chat_history_with_locals, decode_historical_content,
    decode_wire_voice_waveform_bars,
};
use gpui_telegram_desktop::views::composer::voice_gesture::{
    VoiceGestureMachine, VoiceGestureState,
};
use gpui_telegram_desktop::views::stage::cards::{
    DeliveryStatus, MessageContent, MessageDirection, MessageItemModel,
};
use gpui_telegram_desktop::views::{CanonicalComposer, ConversationStage};
use gpui_telegram_media::encode_waveform_5bit;
use serde_json::json;
use tempfile::TempDir;

#[test]
fn test_workspace_attachment_staging_and_security_confinement() {
    let external_dir = TempDir::new().expect("external dir");
    let workspace_dir = TempDir::new().expect("workspace dir");

    let zip_src = external_dir.path().join("Ultra 0刀开通脚本.zip");
    let wav_src = external_dir.path().join("voice_test.wav");
    std::fs::write(&zip_src, b"PK\x03\x04fake-zip-payload-for-bot").expect("write zip");
    std::fs::write(&wav_src, b"RIFF\x24\x00\x00\x00WAVEfmt ").expect("write wav");

    // Path traversal attempt in untrusted filename must be neutralized to basename only.
    assert_eq!(
        sanitize_attachment_filename("../../etc/passwd"),
        "passwd"
    );
    assert_eq!(
        sanitize_attachment_filename("Ultra 0刀开通脚本.zip"),
        "Ultra 0刀开通脚本.zip"
    );

    let attachments = vec![
        LocalTurnAttachment {
            local_path: zip_src.clone(),
            file_name: "Ultra 0刀开通脚本.zip".to_string(),
            mime_type: "application/zip".to_string(),
            size_bytes: 26,
            kind: "document",
            file_id: Some("file_zip_123".to_string()),
            duration_secs: None,
            transcript: None,
        },
        LocalTurnAttachment {
            local_path: wav_src.clone(),
            file_name: "voice_42.wav".to_string(),
            mime_type: "audio/wav".to_string(),
            size_bytes: 16,
            kind: "voice",
            file_id: Some("file_voice_456".to_string()),
            duration_secs: Some(3),
            transcript: None,
        },
    ];

    let staged = stage_local_attachments_for_workspace(workspace_dir.path(), 1001, 7, &attachments);
    assert_eq!(staged.len(), 2);
    assert_eq!(staged[0].file_name, "Ultra 0刀开通脚本.zip");
    assert_eq!(
        staged[0].relative_path,
        "attachments/chat_1001/turn_7_0/Ultra 0刀开通脚本.zip"
    );
    assert!(staged[0].workspace_path.is_file());
    assert_eq!(
        std::fs::read(&staged[0].workspace_path).expect("read staged zip"),
        b"PK\x03\x04fake-zip-payload-for-bot"
    );

    // Every staged file MUST pass strict SecurityEngine::validate_path confinement!
    let sec = SecurityEngine::new(workspace_dir.path());
    for item in &staged {
        let validated_rel = sec
            .validate_path(std::path::Path::new(&item.relative_path))
            .expect("relative staged path must pass workspace confinement");
        assert!(validated_rel.is_file());
        let validated_abs = sec
            .validate_path(&item.workspace_path)
            .expect("absolute staged path must pass workspace confinement");
        assert!(validated_abs.is_file());
    }
    // Original external path outside workspace must remain blocked (fail-closed!).
    assert!(
        sec.validate_path(&zip_src).is_err(),
        "external paths outside workspace must stay blocked by SecurityEngine"
    );

    let prompt = format_prompt_with_staged_attachments("测试这个脚本", &staged, true);
    assert!(prompt.starts_with("测试这个脚本"));
    assert!(prompt.contains("[User Attached Files — Saved in Your Workspace]"));
    assert!(prompt.contains("Ultra 0刀开通脚本.zip"));
    assert!(prompt.contains("attachments/chat_1001/turn_7_0/Ultra 0刀开通脚本.zip"));
    assert!(prompt.contains("speech_to_text"));
    assert!(prompt.contains("read_file"));

    // Pre-transcribed voice attachment embeds transcript directly and skips redundant STT instructions.
    let transcribed_voice = vec![LocalTurnAttachment {
        local_path: wav_src.clone(),
        file_name: "voice_43.wav".to_string(),
        mime_type: "audio/wav".to_string(),
        size_bytes: 16,
        kind: "voice",
        file_id: Some("file_voice_789".to_string()),
        duration_secs: Some(4),
        transcript: Some("请帮我发送金刚经到全球".to_string()),
    }];
    let staged_transcribed =
        stage_local_attachments_for_workspace(workspace_dir.path(), 1001, 8, &transcribed_voice);
    let default_p = default_attachment_prompt(&transcribed_voice, true);
    assert!(default_p.contains("请帮我发送金刚经到全球"));
    assert!(!default_p.contains("speech_to_text"));
    let full_p = format_prompt_with_staged_attachments(&default_p, &staged_transcribed, true);
    assert!(full_p.contains("请帮我发送金刚经到全球"));
    assert!(full_p.contains("已完成自动语音转写"));
    assert!(!full_p.contains("请调用 `speech_to_text`"));
}

#[test]
fn test_default_attachment_prompt_matches_kind() {
    let doc = vec![LocalTurnAttachment {
        local_path: std::path::PathBuf::from("/tmp/a.zip"),
        file_name: "a.zip".to_string(),
        mime_type: "application/zip".to_string(),
        size_bytes: 100,
        kind: "document",
        file_id: None,
        duration_secs: None,
        transcript: None,
    }];
    let doc_zh = default_attachment_prompt(&doc, true);
    assert!(doc_zh.contains("文件附件"));
    assert!(
        !doc_zh.contains("图片"),
        "document prompt must not claim the user sent an image"
    );

    let voice = vec![LocalTurnAttachment {
        local_path: std::path::PathBuf::from("/tmp/v.wav"),
        file_name: "v.wav".to_string(),
        mime_type: "audio/wav".to_string(),
        size_bytes: 1000,
        kind: "voice",
        file_id: None,
        duration_secs: Some(4),
        transcript: None,
    }];
    let voice_zh = default_attachment_prompt(&voice, true);
    assert!(voice_zh.contains("speech_to_text"));
    assert!(voice_zh.contains("语音"));
    let voice_en = default_attachment_prompt(&voice, false);
    assert!(voice_en.contains("speech_to_text"));
}

#[test]
fn test_decode_historical_document_and_audio_captions_and_photo_no_fake_caption() {
    // 1. Document with explicit content.caption
    let hm_doc_explicit: HistoricalMessage = serde_json::from_value(json!({
        "message_id": 10,
        "sender_id": 1,
        "text": "[File: Ultra 0刀开通脚本.zip]\n测试这个脚本",
        "content": {
            "type": "document",
            "data": {
                "file_id": "fid_zip_1",
                "file_name": "Ultra 0刀开通脚本.zip",
                "mime_type": "application/zip",
                "size_bytes": 230400,
                "caption": "测试这个脚本"
            }
        }
    }))
    .expect("deserialize doc explicit");
    match decode_historical_content(&hm_doc_explicit) {
        MessageContent::Document {
            file_name,
            caption,
            size_bytes,
            ..
        } => {
            assert_eq!(file_name, "Ultra 0刀开通脚本.zip");
            assert_eq!(size_bytes, 230400);
            assert_eq!(caption.as_deref(), Some("测试这个脚本"));
        }
        other => panic!("expected Document, got {other:?}"),
    }

    // 2. Legacy server Document without content.caption recovers caption from hm.text
    let hm_doc_legacy: HistoricalMessage = serde_json::from_value(json!({
        "message_id": 11,
        "sender_id": 1,
        "text": "[File: Ultra 0刀开通脚本.zip]\n请帮我分析一下",
        "content": {
            "type": "document",
            "data": {
                "file_id": "fid_zip_2",
                "file_name": "Ultra 0刀开通脚本.zip",
                "mime_type": "application/zip",
                "size_bytes": 230400
            }
        }
    }))
    .expect("deserialize doc legacy");
    match decode_historical_content(&hm_doc_legacy) {
        MessageContent::Document { caption, .. } => {
            assert_eq!(caption.as_deref(), Some("请帮我分析一下"));
        }
        other => panic!("expected Document, got {other:?}"),
    }

    // 3. Document with no caption and placeholder text produces caption: None
    let hm_doc_no_cap: HistoricalMessage = serde_json::from_value(json!({
        "message_id": 12,
        "sender_id": 1,
        "text": "[File: report.pdf]",
        "content": {
            "type": "document",
            "data": {
                "file_id": "fid_pdf_1",
                "file_name": "report.pdf",
                "mime_type": "application/pdf",
                "size_bytes": 1024
            }
        }
    }))
    .expect("deserialize doc no cap");
    match decode_historical_content(&hm_doc_no_cap) {
        MessageContent::Document { caption, .. } => {
            assert_eq!(caption, None);
        }
        other => panic!("expected Document, got {other:?}"),
    }

    // 4. Audio with explicit caption preserves caption
    let hm_audio: HistoricalMessage = serde_json::from_value(json!({
        "message_id": 13,
        "sender_id": 1,
        "text": "[Audio: meeting.mp3]\n帮我整理会议纪要",
        "content": {
            "type": "audio",
            "data": {
                "file_id": "fid_audio_1",
                "duration": 125,
                "title": "meeting.mp3",
                "caption": "帮我整理会议纪要"
            }
        }
    }))
    .expect("deserialize audio");
    match decode_historical_content(&hm_audio) {
        MessageContent::Audio {
            title,
            duration_secs,
            caption,
            ..
        } => {
            assert_eq!(title.as_deref(), Some("meeting.mp3"));
            assert_eq!(duration_secs, 125);
            assert_eq!(caption.as_deref(), Some("帮我整理会议纪要"));
        }
        other => panic!("expected Audio, got {other:?}"),
    }

    // 5. Captionless Photo with explicit `caption: null` must NOT leak filename as fake caption
    let hm_photo_no_cap: HistoricalMessage = serde_json::from_value(json!({
        "message_id": 14,
        "sender_id": 1,
        "text": "IMG_9921.PNG",
        "content": {
            "type": "photo",
            "data": {
                "file_id": "fid_photo_1",
                "width": 800,
                "height": 600,
                "caption": null
            }
        }
    }))
    .expect("deserialize photo");
    match decode_historical_content(&hm_photo_no_cap) {
        MessageContent::Media { caption, .. } => {
            assert_eq!(
                caption, None,
                "captionless photo with explicit null caption must not display filename as caption"
            );
        }
        other => panic!("expected Media, got {other:?}"),
    }
}

#[test]
fn test_decode_wire_voice_waveform_5bit_roundtrip_without_truncation() {
    let original_bars: Vec<u8> = (0..100).map(|i| ((i * 7 + 3) % 32) as u8).collect();
    let packed = encode_waveform_5bit(&original_bars);
    assert_eq!(packed.len(), gpui_telegram_media::TELEGRAM_WAVEFORM_BYTES);
    assert!(
        packed.iter().any(|&b| b > 31),
        "packed 5-bit stream contains byte values > 31"
    );

    let unpacked = decode_wire_voice_waveform_bars(&packed);
    assert_eq!(unpacked.len(), 100);
    assert_eq!(unpacked, original_bars);

    // Also verify end-to-end through decode_historical_content (including transcript hydration)
    let hm_voice: HistoricalMessage = serde_json::from_value(json!({
        "message_id": 20,
        "sender_id": 1,
        "text": "[Voice message (6s)]\n帮我发送金刚经",
        "content": {
            "type": "voice",
            "data": {
                "file_id": "fid_voice_99",
                "duration_seconds": 6,
                "waveform": packed,
                "mime_type": "audio/wav",
                "size_bytes": 96000,
                "transcript": "帮我发送金刚经"
            }
        }
    }))
    .expect("deserialize voice");
    match decode_historical_content(&hm_voice) {
        MessageContent::Voice {
            duration_secs,
            waveform_5bit,
            transcript,
            ..
        } => {
            assert_eq!(duration_secs, 6);
            assert_eq!(waveform_5bit, original_bars);
            assert_eq!(transcript.as_deref(), Some("帮我发送金刚经"));
        }
        other => panic!("expected Voice, got {other:?}"),
    }
}

#[test]
fn test_voice_gesture_live_sync_and_composer_submit_with_file_and_caption() {
    // 1. VoiceGestureMachine::sync_live_sample updates exact elapsed time + bounded VU bars
    let mut vg = VoiceGestureMachine::new();
    vg.on_press_start(100.0, 100.0);
    vg.sync_live_sample(0.12, 0.5);
    assert!((vg.duration_secs() - 0.12).abs() < 0.001);
    assert_eq!(vg.waveform_samples.last().copied(), Some(16));

    // Lock into hands-free mode, continue ticking live samples, then stop_and_send
    vg.lock();
    assert!(vg.is_locked());
    for i in 0..260 {
        vg.sync_live_sample(0.12 + (i as f32) * 0.06, ((i % 10) as f32) / 10.0);
    }
    assert!(
        vg.waveform_samples.len() <= 240,
        "rolling VU waveform buffer must stay bounded"
    );
    vg.stop_and_send();
    assert!(matches!(vg.state, VoiceGestureState::Completed { .. }));

    // 2. CanonicalComposer voice recording methods never emit legacy `submitted_attachment = Some("voice")`
    let mut composer = CanonicalComposer::new();
    composer.start_voice_recording(10.0, 10.0);
    composer.lock_voice_recording();
    assert!(composer.voice_gesture.is_locked());
    composer.send_voice_recording();
    assert!(matches!(
        composer.voice_gesture.state,
        VoiceGestureState::Completed { .. }
    ));
    assert_ne!(
        composer.submitted_attachment.as_deref(),
        Some("voice"),
        "voice sends must flow solely through VoiceGestureState::Completed without dual submitted_attachment trigger"
    );

    // 3. Attaching a zip file + typing caption preserves both in pending_attached_files & pending_attached_caption
    let tmp = TempDir::new().expect("tmp");
    let zip_path = tmp.path().join("Ultra 0刀开通脚本.zip");
    std::fs::write(&zip_path, b"PK\x03\x04test").expect("write zip");
    composer.stage_attachments(vec![zip_path.clone()]);
    composer.set_text("测试这个脚本");
    composer.submit_primary();
    assert_eq!(composer.pending_attached_files, Some(vec![zip_path]));
    assert_eq!(
        composer.pending_attached_caption.as_deref(),
        Some("测试这个脚本")
    );
    assert!(composer.submitted_message.is_none());
}

#[test]
fn test_optimistic_voice_reconciliation_prevents_duplicate_bubbles() {
    let chat_id = 500u64;
    let client_nonce = 999_001u64;
    let server_msg_id = 42u64;

    let mut stage = ConversationStage::new();
    stage.set_chat(chat_id, "Bot", "bot", "BO", 0x3390EC);

    let optimistic = MessageItemModel {
        id: client_nonce,
        sender_id: 1,
        avatar_initials: "ME".to_string(),
        avatar_color: 0x3390EC,
        sender_name: "Me".to_string(),
        direction: MessageDirection::Outgoing,
        timestamp: String::new(),
        delivery_status: DeliveryStatus::Sending,
        reply_to: None,
        reactions: Vec::new(),
        content: MessageContent::Voice {
            file_id: Some("fid_voice_1".to_string()),
            duration_secs: 3,
            waveform_5bit: vec![4, 12, 24, 18, 9],
            playback_position_secs: 0.0,
            is_playing: false,
            playback_speed: 1.0,
            transcript: Some("测试语音".to_string()),
        },
        bot_keyboard: None,
        is_pinned: false,
    };
    stage.add_message(optimistic);
    assert_eq!(stage.messages.len(), 1);

    // Reconcile optimistic client_nonce -> authoritative server_msg_id in BOTH active messages
    // and cached chat_histories (matching shell_calls_rtc.rs) before reloading history
    assert!(reconcile_stage_message_list(
        &mut stage.messages,
        client_nonce,
        server_msg_id,
        DeliveryStatus::Sent,
    ));
    if let Some(hist) = stage.chat_histories.get_mut(&chat_id) {
        assert!(reconcile_stage_message_list(
            hist,
            client_nonce,
            server_msg_id,
            DeliveryStatus::Sent,
        ));
    }
    stage.remap_message_id(client_nonce, server_msg_id);
    assert_eq!(stage.messages[0].id, server_msg_id);
    assert_eq!(stage.messages[0].delivery_status, DeliveryStatus::Sent);

    // Authoritative server history reload with server_msg_id must result in EXACTLY ONE bubble!
    let server_voice = MessageItemModel {
        id: server_msg_id,
        sender_id: 1,
        avatar_initials: "ME".to_string(),
        avatar_color: 0x3390EC,
        sender_name: "Me".to_string(),
        direction: MessageDirection::Outgoing,
        timestamp: "12:00".to_string(),
        delivery_status: DeliveryStatus::Sent,
        reply_to: None,
        reactions: Vec::new(),
        content: MessageContent::Voice {
            file_id: Some("fid_voice_1".to_string()),
            duration_secs: 3,
            waveform_5bit: vec![4, 12, 24, 18, 9],
            playback_position_secs: 0.0,
            is_playing: false,
            playback_speed: 1.0,
            transcript: Some("测试语音".to_string()),
        },
        bot_keyboard: None,
        is_pinned: false,
    };
    apply_authoritative_chat_history_with_locals(
        &mut stage,
        chat_id,
        vec![server_voice],
        &HashSet::new(),
        &[],
    );
    assert_eq!(
        stage.messages.len(),
        1,
        "reconciled voice message must never duplicate on authoritative history reload"
    );
    assert_eq!(stage.messages[0].id, server_msg_id);
}
