use crate::capture::CapturedFrame;
use crate::error::{EngineResult, RemoteEngineError};
use crate::is_headless_test_env;
use gpui_telegram_proto::remote_control_contracts::{
    ColorSubsampling, RemoteDirtyRectDto, RemoteSessionTelemetryDto, RemoteStreamSettingsDto,
    StreamCodec, StreamQuality,
};
use image::{DynamicImage, ImageFormat, RgbImage};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::Cursor;

const EMBEDDED_CODEC_PROFILES_JSON: &str = include_str!("codec_profiles.json");
const ABR_TELEMETRY_WINDOW_MS: i64 = 2_000;
const ABR_TELEMETRY_MAX_SAMPLES: usize = 120;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodecProfileRule {
    pub id: String,
    pub os: String,
    pub gpu_vendor: String,
    pub preferred_codecs: Vec<StreamCodec>,
    pub supports_444: bool,
    pub supports_hdr: bool,
    pub max_fps: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodecProfileConfig {
    pub version: u32,
    pub rules: Vec<CodecProfileRule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedFramePacket {
    pub codec: StreamCodec,
    pub width: u32,
    pub height: u32,
    pub is_keyframe: bool,
    pub timestamp_ms: i64,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NetworkMetricsSample {
    pub rtt_ms: u32,
    pub packet_loss_pct: f32,
    pub decode_time_ms: u32,
    pub queue_depth: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbrDecision {
    pub target_fps: u32,
    pub quality: StreamQuality,
    pub bitrate_kbps: u32,
    pub color_mode: ColorSubsampling,
    pub downgraded: bool,
}

#[derive(Debug, Clone, Copy)]
struct EncodedFrameSample {
    ts_ms: i64,
    bytes: usize,
    encode_ms: u32,
    unchanged: bool,
}

/// Fast 64-bit FNV-1a content hash over frame pixel or encoded bytes for zero-bandwidth idle skip.
pub fn compute_frame_hash(bytes: &[u8]) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = FNV_OFFSET ^ (bytes.len() as u64);
    let mut chunks = bytes.chunks_exact(8);
    for chunk in chunks.by_ref() {
        let word = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        hash ^= word;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    for &b in chunks.remainder() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Detects changed `tile_size x tile_size` pixel tiles between two equal-dimension RGBA8 buffers.
pub fn compute_dirty_rects(
    prev_rgba: &[u8],
    curr_rgba: &[u8],
    width: u32,
    height: u32,
    tile_size: u32,
) -> Vec<RemoteDirtyRectDto> {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if width == 0
        || height == 0
        || prev_rgba.len() != expected
        || curr_rgba.len() != expected
    {
        return Vec::new();
    }
    let tile = tile_size.clamp(16, 256);
    let stride = (width as usize) * 4;
    let mut dirty = Vec::new();
    let mut ty = 0u32;
    while ty < height {
        let th = tile.min(height - ty);
        let mut tx = 0u32;
        while tx < width {
            let tw = tile.min(width - tx);
            let mut changed = false;
            let row_bytes = (tw as usize) * 4;
            let x_byte = (tx as usize) * 4;
            for row in 0..th {
                let offset = ((ty + row) as usize) * stride + x_byte;
                if prev_rgba[offset..offset + row_bytes] != curr_rgba[offset..offset + row_bytes] {
                    changed = true;
                    break;
                }
            }
            if changed {
                dirty.push(RemoteDirtyRectDto {
                    x: tx,
                    y: ty,
                    width: tw,
                    height: th,
                });
            }
            tx += tile;
        }
        ty += tile;
    }
    dirty
}

/// Adaptive Bitrate, JPEG quality, scale & FPS controller responding to real RTT, packet loss,
/// decode latency, and host encode times.
#[derive(Debug, Clone)]
pub struct AbrController {
    base: RemoteStreamSettingsDto,
    current: AbrDecision,
    stable_good_samples: u32,
    recent_frames: VecDeque<EncodedFrameSample>,
    last_encode_ms: u32,
    last_width: u32,
    last_height: u32,
    last_codec: String,
    last_rtt_ms: u32,
    last_packet_loss_pct: f32,
}

impl AbrController {
    pub fn new(initial: RemoteStreamSettingsDto) -> Self {
        let decision = Self::decision_from_base(&initial);
        Self {
            base: initial,
            current: decision,
            stable_good_samples: 0,
            recent_frames: VecDeque::with_capacity(ABR_TELEMETRY_MAX_SAMPLES),
            last_encode_ms: 0,
            last_width: 0,
            last_height: 0,
            last_codec: "jpeg".to_string(),
            last_rtt_ms: 0,
            last_packet_loss_pct: 0.0,
        }
    }

    fn decision_from_base(base: &RemoteStreamSettingsDto) -> AbrDecision {
        AbrDecision {
            target_fps: base.target_fps.clamp(15, 144),
            quality: base.quality,
            bitrate_kbps: Self::bitrate_for_quality(base.quality),
            color_mode: base.color_mode,
            downgraded: false,
        }
    }

    fn bitrate_for_quality(q: StreamQuality) -> u32 {
        match q {
            StreamQuality::Smooth => 2_500,
            StreamQuality::Hd | StreamQuality::Auto => 6_000,
            StreamQuality::Ultra4K => 16_000,
            StreamQuality::Original => 25_000,
        }
    }

    pub fn settings(&self) -> &RemoteStreamSettingsDto {
        &self.base
    }

    /// Applies updated stream settings (e.g. from `RemoteComputerOp::SetStreamConfig`) so capture
    /// quality, FPS pacing, and scaling respond immediately.
    pub fn update_settings(&mut self, settings: RemoteStreamSettingsDto) -> AbrDecision {
        self.base = settings;
        self.stable_good_samples = 0;
        self.current = Self::decision_from_base(&self.base);
        self.current
    }

    pub fn current_decision(&self) -> AbrDecision {
        self.current
    }

    /// Returns the adaptive JPEG quality (`30..=95`) matching the current ABR decision.
    pub fn recommended_jpeg_quality(&self) -> u8 {
        match (self.current.quality, self.current.downgraded) {
            (StreamQuality::Smooth, true) => 48,
            (StreamQuality::Smooth, false) => 58,
            (StreamQuality::Hd | StreamQuality::Auto, true) => 62,
            (StreamQuality::Hd | StreamQuality::Auto, false) => 74,
            (StreamQuality::Ultra4K, true) => 72,
            (StreamQuality::Ultra4K, false) => 84,
            (StreamQuality::Original, true) => 80,
            (StreamQuality::Original, false) => 92,
        }
    }

    /// Returns optional `(max_width, max_height)` caps matching the current ABR quality preset.
    pub fn recommended_max_dimensions(&self) -> (Option<u32>, Option<u32>) {
        match (self.current.quality, self.current.downgraded) {
            (StreamQuality::Smooth, true) => (Some(1024), Some(640)),
            (StreamQuality::Smooth, false) => (Some(1280), Some(720)),
            (StreamQuality::Hd | StreamQuality::Auto, true) => (Some(1440), Some(900)),
            (StreamQuality::Hd | StreamQuality::Auto, false) => (Some(1920), Some(1080)),
            (StreamQuality::Ultra4K, _) => (Some(3840), Some(2160)),
            (StreamQuality::Original, _) => (None, None),
        }
    }

    pub fn observe(&mut self, sample: NetworkMetricsSample) -> AbrDecision {
        self.last_rtt_ms = sample.rtt_ms;
        self.last_packet_loss_pct = sample.packet_loss_pct;
        let severe = sample.rtt_ms >= 150
            || sample.packet_loss_pct >= 3.0
            || sample.decode_time_ms >= 35
            || sample.queue_depth >= 6;
        let moderate = sample.rtt_ms >= 80
            || sample.packet_loss_pct >= 1.0
            || sample.decode_time_ms >= 20
            || sample.queue_depth >= 3;

        if severe {
            self.stable_good_samples = 0;
            self.current = AbrDecision {
                target_fps: self.base.target_fps.min(30),
                quality: StreamQuality::Smooth,
                bitrate_kbps: 1_500,
                color_mode: ColorSubsampling::Yuv420,
                downgraded: true,
            };
        } else if moderate {
            self.stable_good_samples = 0;
            self.current = AbrDecision {
                target_fps: self.base.target_fps.min(60),
                quality: StreamQuality::Hd,
                bitrate_kbps: 4_500,
                color_mode: ColorSubsampling::Yuv420,
                downgraded: true,
            };
        } else {
            self.stable_good_samples = self.stable_good_samples.saturating_add(1);
            if !self.current.downgraded || self.stable_good_samples >= 3 {
                self.current = Self::decision_from_base(&self.base);
            }
        }
        self.current
    }

    /// Records a real captured/encoded frame sample to drive measured FPS, bitrate, and CPU-bound
    /// encode-time ABR adaptation.
    pub fn record_frame_encoded(
        &mut self,
        bytes: usize,
        encode_ms: u32,
        unchanged: bool,
        width: u32,
        height: u32,
        codec: &str,
    ) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.record_frame_encoded_at(now_ms, bytes, encode_ms, unchanged, width, height, codec);
    }

    pub fn record_frame_encoded_at(
        &mut self,
        ts_ms: i64,
        bytes: usize,
        encode_ms: u32,
        unchanged: bool,
        width: u32,
        height: u32,
        codec: &str,
    ) {
        self.last_encode_ms = encode_ms;
        if width > 0 && height > 0 {
            self.last_width = width;
            self.last_height = height;
        }
        if !codec.is_empty() {
            self.last_codec = codec.to_string();
        }
        if self.recent_frames.len() >= ABR_TELEMETRY_MAX_SAMPLES {
            self.recent_frames.pop_front();
        }
        self.recent_frames.push_back(EncodedFrameSample {
            ts_ms,
            bytes,
            encode_ms,
            unchanged,
        });
        while let Some(front) = self.recent_frames.front() {
            if ts_ms.saturating_sub(front.ts_ms) > ABR_TELEMETRY_WINDOW_MS {
                self.recent_frames.pop_front();
            } else {
                break;
            }
        }
        // Adapt downward automatically if host encoding itself becomes CPU-bound.
        if !unchanged && encode_ms >= 90 {
            self.observe(NetworkMetricsSample {
                rtt_ms: self.last_rtt_ms,
                packet_loss_pct: self.last_packet_loss_pct,
                decode_time_ms: 40,
                queue_depth: 0,
            });
        } else if !unchanged && encode_ms >= 45 {
            self.observe(NetworkMetricsSample {
                rtt_ms: self.last_rtt_ms,
                packet_loss_pct: self.last_packet_loss_pct,
                decode_time_ms: 22,
                queue_depth: 0,
            });
        }
    }

    pub fn measured_fps(&self) -> u32 {
        let count = self.recent_frames.len();
        if count == 0 {
            return 0;
        }
        if count == 1 {
            return 1;
        }
        let first_ts = self.recent_frames.front().map(|s| s.ts_ms).unwrap_or(0);
        let last_ts = self.recent_frames.back().map(|s| s.ts_ms).unwrap_or(0);
        let span_ms = last_ts.saturating_sub(first_ts).max(1);
        let active_frames = self.recent_frames.iter().filter(|s| !s.unchanged).count();
        let numerator = if active_frames > 0 { active_frames } else { count };
        (((numerator as f64) * 1000.0) / (span_ms as f64)).round() as u32
    }

    pub fn measured_bitrate_kbps(&self) -> u32 {
        if self.recent_frames.is_empty() {
            return 0;
        }
        let total_bytes: usize = self.recent_frames.iter().map(|s| s.bytes).sum();
        let first_ts = self.recent_frames.front().map(|s| s.ts_ms).unwrap_or(0);
        let last_ts = self.recent_frames.back().map(|s| s.ts_ms).unwrap_or(0);
        let span_ms = last_ts.saturating_sub(first_ts).max(1000);
        (((total_bytes as f64) * 8.0) / (span_ms as f64)).round() as u32
    }

    pub fn last_encode_ms(&self) -> u32 {
        self.last_encode_ms
    }

    pub fn avg_encode_ms(&self) -> u32 {
        let mut sum = 0u64;
        let mut count = 0u64;
        for s in &self.recent_frames {
            if !s.unchanged {
                sum = sum.saturating_add(u64::from(s.encode_ms));
                count += 1;
            }
        }
        if count > 0 {
            (sum / count) as u32
        } else {
            self.last_encode_ms
        }
    }

    pub fn telemetry_snapshot(
        &self,
        session_id: &str,
        rtt_ms: u32,
        packet_loss_pct: f32,
        decode_ms: u32,
        relay_mode: &str,
    ) -> RemoteSessionTelemetryDto {
        RemoteSessionTelemetryDto {
            session_id: session_id.to_string(),
            rtt_ms: if rtt_ms > 0 { rtt_ms } else { self.last_rtt_ms },
            fps: self.measured_fps(),
            bitrate_kbps: self.measured_bitrate_kbps(),
            packet_loss_pct: if packet_loss_pct > 0.0 {
                packet_loss_pct
            } else {
                self.last_packet_loss_pct
            },
            encode_ms: self.avg_encode_ms(),
            decode_ms,
            codec: self.last_codec.clone(),
            relay_mode: relay_mode.to_string(),
            width: self.last_width,
            height: self.last_height,
            last_frame_age_ms: None,
            target_idle: self.measured_fps() == 0,
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_videotoolbox {
    #[link(name = "VideoToolbox", kind = "framework")]
    unsafe extern "C" {
        fn VTIsHardwareDecodeSupported(codec_type: u32) -> u8;
    }

    const K_CM_VIDEO_CODEC_TYPE_H264: u32 = u32::from_be_bytes(*b"avc1");
    const K_CM_VIDEO_CODEC_TYPE_HEVC: u32 = u32::from_be_bytes(*b"hvc1");

    pub fn supports_hardware_hevc() -> bool {
        unsafe { VTIsHardwareDecodeSupported(K_CM_VIDEO_CODEC_TYPE_HEVC) != 0 }
    }

    pub fn supports_hardware_h264() -> bool {
        unsafe { VTIsHardwareDecodeSupported(K_CM_VIDEO_CODEC_TYPE_H264) != 0 }
    }
}

pub struct VideoCodecEngine {
    config: CodecProfileConfig,
}

impl Default for VideoCodecEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoCodecEngine {
    pub fn new() -> Self {
        let config = serde_json::from_str(EMBEDDED_CODEC_PROFILES_JSON).unwrap_or(CodecProfileConfig {
            version: 1,
            rules: Vec::new(),
        });
        Self { config }
    }

    pub fn embedded_profiles_json() -> &'static str {
        EMBEDDED_CODEC_PROFILES_JSON
    }

    pub fn profiles(&self) -> &[CodecProfileRule] {
        &self.config.rules
    }

    pub fn videotoolbox_hardware_ready(&self) -> (bool, bool) {
        if is_headless_test_env() {
            return (false, false);
        }
        #[cfg(target_os = "macos")]
        {
            (
                macos_videotoolbox::supports_hardware_h264(),
                macos_videotoolbox::supports_hardware_hevc(),
            )
        }
        #[cfg(not(target_os = "macos"))]
        {
            (false, false)
        }
    }

    pub fn negotiate_codec(
        &self,
        requested: StreamCodec,
        gpu_vendor: Option<&str>,
        os: &str,
        hdr: bool,
        color: ColorSubsampling,
    ) -> StreamCodec {
        let vendor = gpu_vendor.unwrap_or("unknown").to_ascii_lowercase();
        let os_norm = os.to_ascii_lowercase();
        let matched = self
            .config
            .rules
            .iter()
            .find(|r| r.os == os_norm && r.gpu_vendor == vendor)
            .or_else(|| self.config.rules.iter().find(|r| r.os == os_norm));

        let Some(rule) = matched else {
            return if requested == StreamCodec::Auto {
                StreamCodec::JpegFallback
            } else {
                requested
            };
        };

        if requested != StreamCodec::Auto && rule.preferred_codecs.contains(&requested) {
            if hdr && !rule.supports_hdr && requested == StreamCodec::H265 {
                return StreamCodec::H264;
            }
            if color == ColorSubsampling::TrueColor444 && !rule.supports_444 {
                return StreamCodec::H264;
            }
            return requested;
        }

        if hdr && !rule.supports_hdr {
            return StreamCodec::H264;
        }
        if color == ColorSubsampling::TrueColor444 && !rule.supports_444 {
            return StreamCodec::H264;
        }

        rule.preferred_codecs
            .first()
            .copied()
            .unwrap_or(StreamCodec::JpegFallback)
    }

    /// Honestly encodes a captured frame into adaptive JPEG (`StreamCodec::JpegFallback`).
    /// Never mislabels raw PNG/JPEG bytes as H.264/H.265/VP8!
    pub fn encode_frame(
        &self,
        frame: &CapturedFrame,
        settings: &RemoteStreamSettingsDto,
    ) -> EngineResult<EncodedFramePacket> {
        let quality = AbrController::new(settings.clone()).recommended_jpeg_quality();
        let payload = if frame.mime_type == "image/jpeg" {
            frame.data.clone()
        } else if frame.mime_type == "image/png" {
            let decoded = image::load_from_memory_with_format(&frame.data, ImageFormat::Png)
                .map_err(|e| RemoteEngineError::Other(format!("PNG decode error: {e}")))?;
            let rgb = decoded.to_rgb8();
            let mut out = Cursor::new(Vec::new());
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
            enc.encode_image(&rgb)
                .map_err(|e| RemoteEngineError::Other(format!("JPEG transcode error: {e}")))?;
            out.into_inner()
        } else if frame.mime_type == "application/octet-stream" {
            let expected = (frame.width as usize)
                .saturating_mul(frame.height as usize)
                .saturating_mul(4);
            if frame.data.len() != expected {
                return Err(RemoteEngineError::InvalidArgument(format!(
                    "BGRA8 frame byte length {} does not match {}x{}x4",
                    frame.data.len(),
                    frame.width,
                    frame.height
                )));
            }
            let mut rgb_raw = Vec::with_capacity(
                (frame.width as usize)
                    .saturating_mul(frame.height as usize)
                    .saturating_mul(3),
            );
            for px in frame.data.chunks_exact(4) {
                rgb_raw.push(px[2]);
                rgb_raw.push(px[1]);
                rgb_raw.push(px[0]);
            }
            let rgb = RgbImage::from_raw(frame.width, frame.height, rgb_raw).ok_or_else(|| {
                RemoteEngineError::Other("failed to construct RGB image from BGRA8".into())
            })?;
            let mut out = Cursor::new(Vec::new());
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
            enc.encode_image(&DynamicImage::ImageRgb8(rgb))
                .map_err(|e| RemoteEngineError::Other(format!("BGRA->JPEG encode error: {e}")))?;
            out.into_inner()
        } else {
            return Err(RemoteEngineError::InvalidArgument(format!(
                "unsupported captured frame mime_type '{}'",
                frame.mime_type
            )));
        };

        Ok(EncodedFramePacket {
            codec: StreamCodec::JpegFallback,
            width: frame.width,
            height: frame.height,
            is_keyframe: true,
            timestamp_ms: frame.captured_at_ms,
            payload,
        })
    }

    /// Explicitly requests hardware bitstream encoding (`H264` / `H265` / `Vp8`).
    /// Returns honest `Unavailable` when no hardware compression session is active rather than
    /// passing raw image bytes through with a fake codec tag.
    pub fn encode_hardware_stream(
        &self,
        _frame: &CapturedFrame,
        codec: StreamCodec,
    ) -> EngineResult<EncodedFramePacket> {
        Err(RemoteEngineError::Unavailable(format!(
            "hardware bitstream encoder for {codec:?} is not active on this host; use adaptive JPEG framing"
        )))
    }
}
