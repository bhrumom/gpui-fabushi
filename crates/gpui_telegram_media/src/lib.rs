pub mod chunked_upload;
pub mod range_stream;
pub mod thumbnails;
pub mod waveform;

pub use chunked_upload::{
    recommend_part_size, ChunkedUploadSession, BIG_FILE_THRESHOLD, PART_SIZE_128KB, PART_SIZE_1MB,
    PART_SIZE_256KB, PART_SIZE_32KB, PART_SIZE_512KB, PART_SIZE_64KB,
};
pub use range_stream::{ByteRange, RangeError, RangeStreamAdapter};
pub use thumbnails::{
    fit_dimensions_downscale_only, shrink_to_keep_aspect, DecodedImageRgba, ImageMetadata,
    ThumbnailGenerator, ThumbnailPreset,
};
pub use media::capture::{
    AudioFrame, AudioFrameCallback, CoreAudioCaptureSource, DeviceState, MediaCaptureError,
    MediaDeviceInfo, MediaDeviceKind, MediaDeviceSource, MockAudioMode, MockAudioSource,
    MockScreenSource, MockVideoSource, ScreenFrame, ScreenFrameCallback, VideoFrame,
    VideoFrameCallback, VideoPixelFormat,
};
pub use media::audio::{
    compute_pcm_rms_level, decode_wav_pcm, encode_wav_i16, enumerate_audio_devices,
    find_lyric_index_at, midi_note_to_hz, parse_chord_symbol_to_midi, slice_pcm_to_wav_from_ms,
    slice_wav_from_offset_ms, synthesize_music_track_wav, transform_wav_speed_volume,
    waveform_from_pcm_i16, AudioBackendKind, AudioPlaybackEngine, CaptureBackendKind,
    DecodedAudioPcm, LivePcmCallback, MusicPlaybackState, MusicRepeatMode, MusicTrackEntry,
    MusicTransportEngine, MusicTransportSnapshot, RecordedVoiceNote, SynthAdsr, SynthChord,
    SynthInstrument, SynthLyricLine, SynthNote, SynthTrackInput, SynthWaveformKind,
    SynthesizedTrackAudio, VoiceRecorder,
};
pub use media::video_decoder::{
    build_minimal_mp4_container, probe_mp4_header_pure_rust, DecodedVideoFrame, RecordedVideoNote,
    RoundVideoNoteRecorder, VideoDecodeBackend, VideoFramePlayer, VideoMetadata,
    ROUND_VIDEO_DIAMETER,
};
pub use waveform::{
    decode_waveform_5bit, decode_waveform_to_floats, encode_waveform_5bit,
    encode_waveform_from_floats, normalize_pcm_peaks, resample_and_normalize_waveform,
    MINIMAL_PEAK_FLOOR, PEAK_AVERAGE_RATIO, TELEGRAM_WAVEFORM_BARS, TELEGRAM_WAVEFORM_BYTES,
    WAVEFORM_MAX_VALUE,
};

pub mod editor;
pub use editor::*;
pub mod media;
pub use media::*;

/// Current UTC Unix timestamp in milliseconds via `std::time::SystemTime`.
#[inline]
pub(crate) fn unix_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// Current UTC Unix timestamp in microseconds via `std::time::SystemTime`.
#[inline]
pub(crate) fn unix_now_us() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// Current UTC Unix timestamp in nanoseconds via `std::time::SystemTime`.
#[inline]
pub(crate) fn unix_now_ns() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}
