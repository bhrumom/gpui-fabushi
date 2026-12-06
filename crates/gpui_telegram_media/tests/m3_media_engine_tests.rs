use gpui_telegram_media::media::audio::media_audio::PlayerState;
use gpui_telegram_media::{
    build_minimal_mp4_container, decode_wav_pcm, encode_wav_i16, enumerate_audio_devices,
    transform_wav_speed_volume, AudioPlaybackEngine, DecodedVideoFrame, RoundVideoNoteRecorder,
    VideoDecodeBackend, VideoFramePlayer, VoiceRecorder, ROUND_VIDEO_DIAMETER,
    TELEGRAM_WAVEFORM_BYTES,
};
use image::{DynamicImage, ImageFormat, RgbaImage};
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn sine_pcm_i16(sample_rate: u32, duration_ms: u32, freq_hz: f64, amplitude: f64) -> Vec<i16> {
    let count = ((sample_rate as u64 * duration_ms as u64) / 1000) as usize;
    (0..count)
        .map(|i| {
            let t = i as f64 / sample_rate as f64;
            ((2.0 * std::f64::consts::PI * freq_hz * t).sin() * amplitude)
                .clamp(-32767.0, 32767.0) as i16
        })
        .collect()
}

#[test]
fn audio_playback_cross_platform_lifecycle_seek_speed_and_end() {
    let mut engine = AudioPlaybackEngine::new();
    let pcm = sine_pcm_i16(16_000, 120, 440.0, 16_000.0);

    engine
        .play_pcm_i16("voice_test_track", &pcm, 16_000, 1)
        .expect("cross-platform playback must not fail on headless Linux/Windows/macOS");
    assert_eq!(engine.state(), PlayerState::Playing);
    assert_eq!(engine.current_track_key(), Some("voice_test_track"));
    assert_eq!(engine.duration_ms(), 120);
    let _backend = engine.active_backend();

    engine.pause().expect("pause succeeds");
    assert_eq!(engine.state(), PlayerState::Paused);

    engine.seek_ms(60).expect("seek while paused succeeds");
    assert_eq!(engine.position_ms(), 60);

    engine.resume().expect("resume succeeds");
    assert_eq!(engine.state(), PlayerState::Playing);

    engine.set_speed_live(1.5).expect("live speed 1.5x");
    assert!((engine.speed() - 1.5).abs() < 0.01);
    engine.set_speed_live(2.0).expect("live speed 2.0x");
    assert!((engine.speed() - 2.0).abs() < 0.01);

    // Wait for short remaining audio to reach natural end deterministically.
    std::thread::sleep(Duration::from_millis(160));
    assert_eq!(engine.poll_state(), PlayerState::StoppedAtEnd);
    assert_eq!(engine.position_ms(), engine.duration_ms());

    // Part 2 non-blocking PCM chunk seam
    let chunk = sine_pcm_i16(16_000, 40, 880.0, 8_000.0);
    engine
        .play_pcm_chunk_nonblocking("talk_tts_chunk", &chunk, 16_000, 1)
        .expect("non-blocking pcm chunk playback");
    assert_eq!(engine.current_track_key(), Some("talk_tts_chunk"));
    engine.stop();
    assert_eq!(engine.state(), PlayerState::Stopped);
}

#[test]
fn transform_wav_speed_volume_resamples_and_scales_amplitude() {
    let pcm = sine_pcm_i16(16_000, 400, 440.0, 20_000.0);
    let wav = encode_wav_i16(&pcm, 16_000, 1).expect("encode wav");

    let fast_quiet = transform_wav_speed_volume(&wav, 2.0, 0.5).expect("transform wav");
    let decoded = decode_wav_pcm(&fast_quiet).expect("decode transformed wav");

    assert!(
        (decoded.samples.len() as i64 - (pcm.len() as i64 / 2)).abs() <= 4,
        "2.0x speed should halve sample count"
    );
    let orig_peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    let new_peak = decoded
        .samples
        .iter()
        .map(|s| s.unsigned_abs())
        .max()
        .unwrap_or(0);
    let ratio = new_peak as f64 / orig_peak.max(1) as f64;
    assert!(
        (ratio - 0.5).abs() < 0.08,
        "0.5 volume should roughly halve peak amplitude, got ratio={ratio:.3}"
    );
}

#[test]
fn voice_recorder_cross_platform_live_callback_drain_and_waveform() {
    let mut recorder = VoiceRecorder::new(16_000);
    assert_eq!(recorder.sample_rate(), 16_000);

    let callback_samples = Arc::new(AtomicUsize::new(0));
    let cb_counter = Arc::clone(&callback_samples);
    recorder.set_live_callback(Some(Arc::new(move |chunk, sr| {
        assert_eq!(sr, 16_000);
        cb_counter.fetch_add(chunk.len(), Ordering::SeqCst);
    })));

    recorder.start().expect("recorder start succeeds cross-platform");
    assert!(recorder.is_recording());
    let _backend = recorder.active_backend();

    let chunk1 = sine_pcm_i16(16_000, 60, 520.0, 18_000.0);
    let chunk2 = sine_pcm_i16(16_000, 60, 660.0, 12_000.0);
    recorder.feed_external_pcm_i16(&chunk1);
    assert!(recorder.current_level() > 0);
    let drained1 = recorder.drain_live_pcm_i16();
    assert_eq!(drained1.len(), chunk1.len());
    assert!(recorder.drain_live_pcm_i16().is_empty());

    recorder.feed_external_pcm_i16(&chunk2);
    let drained2 = recorder.drain_live_pcm_i16();
    assert_eq!(drained2.len(), chunk2.len());
    assert_eq!(
        callback_samples.load(Ordering::SeqCst),
        chunk1.len() + chunk2.len()
    );

    let recorded = recorder.stop().expect("recorder stop");
    assert!(!recorder.is_recording());
    assert_eq!(recorded.pcm_samples.len(), chunk1.len() + chunk2.len());
    assert_eq!(recorded.waveform_5bit.len(), TELEGRAM_WAVEFORM_BYTES);
    let decoded = decode_wav_pcm(&recorded.wav_bytes).expect("valid RIFF/WAV");
    assert_eq!(decoded.samples.len(), recorded.pcm_samples.len());

    // Immediate start -> stop without external samples still yields valid WAV & 63B waveform.
    recorder.set_live_callback(None);
    recorder.start().expect("second start");
    let quick = recorder.stop().expect("quick stop");
    assert!(!quick.wav_bytes.is_empty());
    assert_eq!(quick.waveform_5bit.len(), TELEGRAM_WAVEFORM_BYTES);
    assert!(decode_wav_pcm(&quick.wav_bytes).is_ok());

    let (inputs, outputs) = enumerate_audio_devices();
    assert!(!inputs.is_empty());
    assert!(!outputs.is_empty());
}

#[test]
fn video_frame_player_from_frames_png_and_mp4_header() {
    // 1. Direct frames playback, speed, seek, looping vs non-looping
    let frames: Vec<DecodedVideoFrame> = (0..5)
        .map(|i| DecodedVideoFrame {
            width: 8,
            height: 8,
            rgba8: vec![(i * 40) as u8; 8 * 8 * 4],
            pts_ms: i * 100,
            duration_ms: 100,
        })
        .collect();
    let mut player = VideoFramePlayer::from_frames(frames, 10.0, None);
    assert_eq!(player.duration_ms(), 500);
    assert!(!player.is_playing());
    player.play();
    assert!(player.is_playing());
    player.set_speed(2.0);
    let f1_pts = player.tick_ms(100).expect("frame after tick").pts_ms;
    assert_eq!(player.position_ms(), 200);
    assert_eq!(f1_pts, 200);
    player.seek_ms(400);
    assert_eq!(player.current_frame().unwrap().pts_ms, 400);
    player.tick_ms(100);
    assert!(!player.is_playing(), "non-looping stops at end");

    player.set_looping(true);
    player.play();
    player.seek_ms(450);
    player.tick_ms(100);
    assert!(player.is_playing(), "looping stays playing past end");
    assert!(player.position_ms() < 500);

    // 2. Pure-Rust PNG bytes fallback
    let img = RgbaImage::from_pixel(32, 24, image::Rgba([10, 120, 240, 255]));
    let mut png_bytes = Vec::new();
    DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .expect("encode png");
    let png_player = VideoFramePlayer::open_bytes(&png_bytes, 64).expect("open png bytes");
    assert_eq!(png_player.metadata().width, 32);
    assert_eq!(png_player.metadata().height, 24);
    assert!(matches!(
        png_player.metadata().backend,
        VideoDecodeBackend::PureRustImage | VideoDecodeBackend::FfmpegSystem
    ));

    // 3. Synthetic ISO BMFF/MP4 header parsing
    let mp4 = build_minimal_mp4_container(480, 270, 2000);
    let mut mp4_player = VideoFramePlayer::open_bytes(&mp4, 320).expect("open mp4 header");
    assert_eq!(mp4_player.metadata().backend, VideoDecodeBackend::PureRustMp4Header);
    assert_eq!(mp4_player.duration_ms(), 2000);
    assert_eq!(mp4_player.metadata().width, 320);
    assert_eq!(mp4_player.metadata().height, 180);
    let frame0 = mp4_player.current_frame().unwrap().rgba8.clone();
    mp4_player.play();
    mp4_player.tick_ms(1000);
    let frame_mid = mp4_player.current_frame().unwrap().rgba8.clone();
    assert_ne!(frame0, frame_mid, "animated MP4 frames advance over time");
}

#[test]
fn round_video_note_recorder_produces_240px_png_wav_and_playable_mp4() {
    let mut rec = RoundVideoNoteRecorder::new();
    assert_eq!(rec.diameter(), ROUND_VIDEO_DIAMETER);
    rec.start().expect("start round video note");
    assert!(rec.is_recording());

    // Push non-square 320x240 RGBA frame -> must center-crop to 240x240.
    let frame = vec![140u8; 320 * 240 * 4];
    rec.push_rgba_frame(320, 240, &frame, 0).expect("push frame 0");
    rec.push_rgba_frame(320, 240, &frame, 66).expect("push frame 1");
    rec.feed_audio_pcm_i16(&sine_pcm_i16(48_000, 120, 440.0, 10_000.0));

    let note = rec.stop().expect("stop round video note");
    assert_eq!(note.diameter, 240);
    assert_eq!(note.frame_count, 2);
    assert!(note.duration_secs >= 1);
    assert!(decode_wav_pcm(&note.wav_bytes).is_ok());

    let thumb = image::load_from_memory(&note.thumbnail_png).expect("valid PNG thumbnail");
    assert_eq!(thumb.width(), 240);
    assert_eq!(thumb.height(), 240);

    let playback = VideoFramePlayer::open_bytes(&note.video_bytes, 240).expect("playable mp4");
    assert_eq!(playback.metadata().width, 240);
    assert_eq!(playback.metadata().height, 240);
}

#[test]
fn voice_recorder_silence_detection_and_elapsed_metrics() {
    let mut rec = VoiceRecorder::new(16_000);
    rec.start_capturing(true).expect("start with headless fallback");
    assert!(rec.is_recording());
    std::thread::sleep(Duration::from_millis(30));
    assert!(rec.elapsed_ms() >= 20);
    // Feed pure silence -> must be flagged effectively silent
    rec.feed_external_pcm_i16(&vec![0i16; 1600]);
    assert!(rec.captured_samples_count() >= 1600);
    let silent_note = rec.stop().expect("stop silent note");
    assert!(silent_note.is_effectively_silent());
    assert_eq!(silent_note.peak_amplitude, 0);

    // Now feed an actual audible tone -> peak_amplitude > 1000 and NOT silent
    rec.start_capturing(true).expect("restart recorder");
    let tone = sine_pcm_i16(16_000, 120, 440.0, 12_000.0);
    rec.feed_external_pcm_i16(&tone);
    let loud_note = rec.stop().expect("stop loud note");
    assert!(!loud_note.is_effectively_silent());
    assert!(loud_note.peak_amplitude > 10_000);
    assert_eq!(loud_note.waveform_5bit.len(), TELEGRAM_WAVEFORM_BYTES);
    assert!(loud_note.waveform_bars.iter().any(|&b| b > 0));
}

