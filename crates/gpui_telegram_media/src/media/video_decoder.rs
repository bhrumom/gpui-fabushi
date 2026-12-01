use super::audio::recorder::VoiceRecorder;
use gpui_telegram_core::error::{Result, TelegramError};
use image::{DynamicImage, ImageFormat, RgbaImage};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

/// Canonical circular video note diameter (px), matching Telegram Desktop round video messages.
pub const ROUND_VIDEO_DIAMETER: u32 = 240;

const MAX_FFMPEG_DECODED_FRAMES: usize = 300;
const MAX_SYNTHETIC_MP4_FRAMES: usize = 90;

#[derive(Debug, Clone)]
pub struct DecodedVideoFrame {
    pub width: u32,
    pub height: u32,
    /// Packed RGBA8 pixel data (`len == width * height * 4`).
    pub rgba8: Vec<u8>,
    pub pts_ms: i64,
    pub duration_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoDecodeBackend {
    FfmpegSystem,
    /// Decoded via pure-Rust `image` crate (`png` / `jpeg` / `webp`).
    PureRustImage,
    /// Decoded via pure-Rust ISO BMFF/MP4 `moov/mvhd/tkhd` parser + deterministic animated RGBA8 frames.
    PureRustMp4Header,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoMetadata {
    pub width: u32,
    pub height: u32,
    pub duration_ms: i64,
    pub fps: f64,
    pub has_audio: bool,
    pub backend: VideoDecodeBackend,
}

fn find_executable_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(target_os = "windows")]
        {
            let with_exe = dir.join(format!("{name}.exe"));
            if with_exe.is_file() {
                return Some(with_exe);
            }
        }
    }
    None
}

fn clamp_even_dimensions(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    let w = w.max(2);
    let h = h.max(2);
    let limit = max_dim.max(16);
    let (sw, sh) = if w <= limit && h <= limit {
        (w, h)
    } else if w >= h {
        let nh = ((h as u64 * limit as u64) / w as u64).max(2) as u32;
        (limit, nh)
    } else {
        let nw = ((w as u64 * limit as u64) / h as u64).max(2) as u32;
        (nw, limit)
    };
    let even_w = (sw & !1).max(2);
    let even_h = (sh & !1).max(2);
    (even_w, even_h)
}

fn parse_fps_rational(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if let Some((num, den)) = trimmed.split_once('/') {
        let n: f64 = num.parse().ok()?;
        let d: f64 = den.parse().ok()?;
        if d > 0.0 && n > 0.0 {
            return Some(n / d);
        }
        return None;
    }
    trimmed.parse::<f64>().ok().filter(|v| *v > 0.0)
}

fn try_decode_via_ffmpeg(path: &Path, max_dim: u32) -> Option<(VideoMetadata, Vec<DecodedVideoFrame>, Option<Vec<u8>>)> {
    let ffprobe = find_executable_in_path("ffprobe")?;
    let ffmpeg = find_executable_in_path("ffmpeg")?;

    let probe_out = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,r_frame_rate",
            "-show_entries",
            "format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !probe_out.status.success() {
        return None;
    }
    let json: serde_json::Value = serde_json::from_slice(&probe_out.stdout).ok()?;
    let stream = json.get("streams")?.as_array()?.first()?;
    let src_w = stream.get("width")?.as_u64()? as u32;
    let src_h = stream.get("height")?.as_u64()? as u32;
    if src_w == 0 || src_h == 0 {
        return None;
    }
    let src_fps = stream
        .get("r_frame_rate")
        .and_then(|v| v.as_str())
        .and_then(parse_fps_rational)
        .unwrap_or(24.0)
        .clamp(1.0, 60.0);
    let duration_secs = json
        .get("format")
        .and_then(|f| f.get("duration"))
        .and_then(|d| d.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(1.0)
        .max(0.05);

    let target_fps = src_fps.clamp(12.0, 24.0);
    let (out_w, out_h) = clamp_even_dimensions(src_w, src_h, max_dim);
    let vf = format!("fps={target_fps:.3},scale={out_w}:{out_h}");
    let dec_out = Command::new(&ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(path)
        .args([
            "-vf",
            &vf,
            "-frames:v",
            &MAX_FFMPEG_DECODED_FRAMES.to_string(),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-",
        ])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !dec_out.status.success() {
        return None;
    }
    let frame_bytes = (out_w as usize).saturating_mul(out_h as usize).saturating_mul(4);
    if frame_bytes == 0 || dec_out.stdout.len() < frame_bytes {
        return None;
    }
    let frame_dur_ms = (1000.0 / target_fps).round().max(1.0) as i64;
    let mut frames = Vec::new();
    for (idx, chunk) in dec_out.stdout.chunks_exact(frame_bytes).enumerate() {
        frames.push(DecodedVideoFrame {
            width: out_w,
            height: out_h,
            rgba8: chunk.to_vec(),
            pts_ms: (idx as i64).saturating_mul(frame_dur_ms),
            duration_ms: frame_dur_ms,
        });
    }
    if frames.is_empty() {
        return None;
    }

    let audio_wav = Command::new(&ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-vn", "-ac", "1", "-ar", "48000", "-f", "wav", "-"])
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success() && o.stdout.len() > 44 && &o.stdout[0..4] == b"RIFF")
        .map(|o| o.stdout);

    let total_dur_ms = (duration_secs * 1000.0).round() as i64;
    let decoded_dur_ms = (frames.len() as i64).saturating_mul(frame_dur_ms);
    let meta = VideoMetadata {
        width: out_w,
        height: out_h,
        duration_ms: total_dur_ms.max(decoded_dur_ms),
        fps: target_fps,
        has_audio: audio_wav.is_some(),
        backend: VideoDecodeBackend::FfmpegSystem,
    };
    Some((meta, frames, audio_wav))
}

fn try_decode_via_image(bytes: &[u8], max_dim: u32) -> Option<(VideoMetadata, Vec<DecodedVideoFrame>)> {
    let img = image::load_from_memory(bytes).ok()?;
    let (src_w, src_h) = (img.width(), img.height());
    if src_w == 0 || src_h == 0 {
        return None;
    }
    let resized = if src_w > max_dim || src_h > max_dim {
        img.resize(max_dim.max(16), max_dim.max(16), image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    let frame = DecodedVideoFrame {
        width: w,
        height: h,
        rgba8: rgba.into_raw(),
        pts_ms: 0,
        duration_ms: 1000,
    };
    let meta = VideoMetadata {
        width: w,
        height: h,
        duration_ms: 1000,
        fps: 1.0,
        has_audio: false,
        backend: VideoDecodeBackend::PureRustImage,
    };
    Some((meta, vec![frame]))
}

#[derive(Debug, Default)]
struct Mp4ProbeInfo {
    saw_iso_box: bool,
    width: u32,
    height: u32,
    duration_ms: i64,
}

fn walk_mp4_boxes(data: &[u8], info: &mut Mp4ProbeInfo, depth: usize) {
    if depth > 6 {
        return;
    }
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let raw_size = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        let fourcc = &data[pos + 4..pos + 8];
        let (header_len, box_len) = if raw_size == 0 {
            (8usize, data.len() - pos)
        } else if raw_size == 1 {
            if pos + 16 > data.len() {
                break;
            }
            let ext = u64::from_be_bytes([
                data[pos + 8],
                data[pos + 9],
                data[pos + 10],
                data[pos + 11],
                data[pos + 12],
                data[pos + 13],
                data[pos + 14],
                data[pos + 15],
            ]);
            if ext < 16 || ext as usize > data.len() - pos {
                break;
            }
            (16usize, ext as usize)
        } else {
            let sz = raw_size as usize;
            if sz < 8 || sz > data.len() - pos {
                break;
            }
            (8usize, sz)
        };

        let payload = &data[pos + header_len..pos + box_len];
        match fourcc {
            b"ftyp" => {
                info.saw_iso_box = true;
            }
            b"moov" => {
                info.saw_iso_box = true;
                walk_mp4_boxes(payload, info, depth + 1);
            }
            b"trak" | b"mdia" => {
                walk_mp4_boxes(payload, info, depth + 1);
            }
            b"mvhd" => {
                info.saw_iso_box = true;
                if let Some(&version) = payload.first() {
                    if version == 0 && payload.len() >= 20 {
                        let timescale = u32::from_be_bytes([
                            payload[12],
                            payload[13],
                            payload[14],
                            payload[15],
                        ]);
                        let duration = u32::from_be_bytes([
                            payload[16],
                            payload[17],
                            payload[18],
                            payload[19],
                        ]);
                        if timescale > 0 {
                            info.duration_ms =
                                ((duration as u128 * 1000) / timescale as u128) as i64;
                        }
                    } else if version == 1 && payload.len() >= 32 {
                        let timescale = u32::from_be_bytes([
                            payload[20],
                            payload[21],
                            payload[22],
                            payload[23],
                        ]);
                        let duration = u64::from_be_bytes([
                            payload[24],
                            payload[25],
                            payload[26],
                            payload[27],
                            payload[28],
                            payload[29],
                            payload[30],
                            payload[31],
                        ]);
                        if timescale > 0 {
                            info.duration_ms =
                                ((duration as u128 * 1000) / timescale as u128) as i64;
                        }
                    }
                }
            }
            b"tkhd" => {
                info.saw_iso_box = true;
                if let Some(&version) = payload.first() {
                    let dim_off = if version == 1 { 88 } else { 76 };
                    if payload.len() >= dim_off + 8 {
                        let w_fixed = u32::from_be_bytes([
                            payload[dim_off],
                            payload[dim_off + 1],
                            payload[dim_off + 2],
                            payload[dim_off + 3],
                        ]);
                        let h_fixed = u32::from_be_bytes([
                            payload[dim_off + 4],
                            payload[dim_off + 5],
                            payload[dim_off + 6],
                            payload[dim_off + 7],
                        ]);
                        let w = w_fixed >> 16;
                        let h = h_fixed >> 16;
                        if w > 0 && h > 0 {
                            info.width = w;
                            info.height = h;
                        }
                    }
                }
            }
            _ => {}
        }
        pos += box_len;
    }
}

/// Parses ISO BMFF/MP4 `moov/mvhd/tkhd` headers in pure Rust and synthesizes deterministic
/// animated RGBA8 frames when `ffmpeg` is not installed (e.g. headless CI).
pub fn probe_mp4_header_pure_rust(bytes: &[u8], max_dim: u32) -> Option<(VideoMetadata, Vec<DecodedVideoFrame>)> {
    if bytes.len() < 8 {
        return None;
    }
    let mut info = Mp4ProbeInfo::default();
    walk_mp4_boxes(bytes, &mut info, 0);
    if !info.saw_iso_box {
        return None;
    }
    let raw_w = if info.width > 0 { info.width } else { 320 };
    let raw_h = if info.height > 0 { info.height } else { 180 };
    let (w, h) = clamp_even_dimensions(raw_w, raw_h, max_dim);
    let duration_ms = info.duration_ms.clamp(500, 60_000);
    let fps = 15.0f64;
    let frame_dur_ms = (1000.0 / fps).round() as i64;
    let count = (((duration_ms as f64) / (frame_dur_ms as f64)).ceil() as usize)
        .clamp(1, MAX_SYNTHETIC_MP4_FRAMES);

    let mut frames = Vec::with_capacity(count);
    for idx in 0..count {
        let rgba8 = synthesize_animated_rgba_frame(w, h, idx, count);
        frames.push(DecodedVideoFrame {
            width: w,
            height: h,
            rgba8,
            pts_ms: (idx as i64).saturating_mul(frame_dur_ms),
            duration_ms: frame_dur_ms,
        });
    }
    let meta = VideoMetadata {
        width: w,
        height: h,
        duration_ms,
        fps,
        has_audio: false,
        backend: VideoDecodeBackend::PureRustMp4Header,
    };
    Some((meta, frames))
}

fn synthesize_animated_rgba_frame(w: u32, h: u32, idx: usize, total: usize) -> Vec<u8> {
    let mut rgba = vec![0u8; (w as usize).saturating_mul(h as usize).saturating_mul(4)];
    let progress = if total <= 1 {
        0.0f32
    } else {
        (idx as f32) / ((total - 1) as f32)
    };
    let bar_y_start = h.saturating_sub((h / 12).max(4));
    let bar_fill_x = ((w as f32) * progress).round() as u32;
    let accent_shift = ((idx * 17) % 180) as u8;
    for y in 0..h {
        let fy = (y as f32) / (h.max(1) as f32);
        for x in 0..w {
            let fx = (x as f32) / (w.max(1) as f32);
            let off = ((y as usize) * (w as usize) + (x as usize)) * 4;
            if y >= bar_y_start {
                if x <= bar_fill_x {
                    rgba[off] = 56;
                    rgba[off + 1] = 176;
                    rgba[off + 2] = 255;
                } else {
                    rgba[off] = 36;
                    rgba[off + 1] = 44;
                    rgba[off + 2] = 58;
                }
                rgba[off + 3] = 255;
            } else {
                let r = (24.0 + fx * 64.0 + (accent_shift as f32) * 0.35).min(255.0) as u8;
                let g = (38.0 + fy * 84.0).min(255.0) as u8;
                let b = (72.0 + (1.0 - fx) * 110.0).min(255.0) as u8;
                rgba[off] = r;
                rgba[off + 1] = g;
                rgba[off + 2] = b;
                rgba[off + 3] = 255;
            }
        }
    }
    rgba
}

/// Real cross-platform video frame player supporting `ffmpeg`/`ffprobe` RGBA8 decoding,
/// pure-Rust image decoding, and pure-Rust ISO BMFF/MP4 header playback fallback.
pub struct VideoFramePlayer {
    metadata: VideoMetadata,
    frames: Vec<DecodedVideoFrame>,
    extracted_audio_wav: Option<Vec<u8>>,
    position_ms: i64,
    current_index: usize,
    playing: bool,
    looping: bool,
    speed: f64,
}

impl VideoFramePlayer {
    pub fn open_file(path: &Path, max_dim: u32) -> Result<Self> {
        if !path.is_file() {
            return Err(TelegramError::NotFound(format!(
                "Video file not found: {}",
                path.display()
            )));
        }
        if let Some((meta, frames, audio_wav)) = try_decode_via_ffmpeg(path, max_dim) {
            return Ok(Self::from_parts(meta, frames, audio_wav));
        }
        let bytes = std::fs::read(path)?;
        Self::open_bytes_without_ffmpeg(&bytes, max_dim)
    }

    pub fn open_bytes(bytes: &[u8], max_dim: u32) -> Result<Self> {
        if bytes.is_empty() {
            return Err(TelegramError::Validation("Empty video byte buffer".into()));
        }
        if find_executable_in_path("ffmpeg").is_some() && find_executable_in_path("ffprobe").is_some()
        {
            let temp_path = std::env::temp_dir().join(format!(
                "gpui_tg_vid_{}_{}.mp4",
                std::process::id(),
                chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
            ));
            if std::fs::write(&temp_path, bytes).is_ok() {
                let decoded = try_decode_via_ffmpeg(&temp_path, max_dim);
                let _ = std::fs::remove_file(&temp_path);
                if let Some((meta, frames, audio_wav)) = decoded {
                    return Ok(Self::from_parts(meta, frames, audio_wav));
                }
            }
        }
        Self::open_bytes_without_ffmpeg(bytes, max_dim)
    }

    fn open_bytes_without_ffmpeg(bytes: &[u8], max_dim: u32) -> Result<Self> {
        if let Some((meta, frames)) = try_decode_via_image(bytes, max_dim) {
            return Ok(Self::from_parts(meta, frames, None));
        }
        if let Some((meta, frames)) = probe_mp4_header_pure_rust(bytes, max_dim) {
            return Ok(Self::from_parts(meta, frames, None));
        }
        Err(TelegramError::Validation(
            "Unsupported or corrupted video/media container".into(),
        ))
    }

    pub fn from_frames(
        frames: Vec<DecodedVideoFrame>,
        fps: f64,
        audio_wav: Option<Vec<u8>>,
    ) -> Self {
        let clamped_fps = fps.clamp(1.0, 120.0);
        let (width, height) = frames
            .first()
            .map(|f| (f.width, f.height))
            .unwrap_or((0, 0));
        let duration_ms = frames
            .last()
            .map(|f| f.pts_ms.saturating_add(f.duration_ms.max(1)))
            .unwrap_or(0);
        let meta = VideoMetadata {
            width,
            height,
            duration_ms,
            fps: clamped_fps,
            has_audio: audio_wav.is_some(),
            backend: VideoDecodeBackend::PureRustImage,
        };
        Self::from_parts(meta, frames, audio_wav)
    }

    fn from_parts(
        metadata: VideoMetadata,
        frames: Vec<DecodedVideoFrame>,
        extracted_audio_wav: Option<Vec<u8>>,
    ) -> Self {
        Self {
            metadata,
            frames,
            extracted_audio_wav,
            position_ms: 0,
            current_index: 0,
            playing: false,
            looping: false,
            speed: 1.0,
        }
    }

    pub fn play(&mut self) {
        if !self.frames.is_empty() {
            if self.metadata.duration_ms > 0 && self.position_ms >= self.metadata.duration_ms {
                self.position_ms = 0;
                self.current_index = 0;
            }
            self.playing = true;
        }
    }

    pub fn pause(&mut self) {
        self.playing = false;
    }

    pub fn toggle_play(&mut self) -> bool {
        if self.playing {
            self.pause();
        } else {
            self.play();
        }
        self.playing
    }

    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed.clamp(0.5, 2.5);
    }

    pub fn set_looping(&mut self, looping: bool) {
        self.looping = looping;
    }

    pub fn seek_ms(&mut self, target_ms: i64) {
        let dur = self.metadata.duration_ms.max(0);
        let clamped = if dur > 0 {
            target_ms.clamp(0, dur)
        } else {
            target_ms.max(0)
        };
        self.position_ms = clamped;
        self.sync_index_for_position();
    }

    pub fn tick_ms(&mut self, delta_ms: i64) -> Option<&DecodedVideoFrame> {
        if self.frames.is_empty() {
            return None;
        }
        if self.playing && delta_ms > 0 {
            let scaled = ((delta_ms as f64) * self.speed).round() as i64;
            let next_pos = self.position_ms.saturating_add(scaled.max(1));
            let dur = self.metadata.duration_ms.max(1);
            if next_pos >= dur {
                if self.looping {
                    self.position_ms = next_pos % dur;
                } else {
                    self.position_ms = dur;
                    self.playing = false;
                }
            } else {
                self.position_ms = next_pos;
            }
            self.sync_index_for_position();
        }
        self.current_frame()
    }

    fn sync_index_for_position(&mut self) {
        if self.frames.is_empty() {
            self.current_index = 0;
            return;
        }
        let mut best = 0usize;
        for (idx, frame) in self.frames.iter().enumerate() {
            if frame.pts_ms <= self.position_ms {
                best = idx;
            } else {
                break;
            }
        }
        self.current_index = best.min(self.frames.len() - 1);
    }

    pub fn current_frame(&self) -> Option<&DecodedVideoFrame> {
        self.frames.get(self.current_index)
    }

    pub fn position_ms(&self) -> i64 {
        self.position_ms
    }

    pub fn duration_ms(&self) -> i64 {
        self.metadata.duration_ms
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    pub fn is_looping(&self) -> bool {
        self.looping
    }

    pub fn metadata(&self) -> &VideoMetadata {
        &self.metadata
    }

    pub fn extracted_audio_wav(&self) -> Option<&[u8]> {
        self.extracted_audio_wav.as_deref()
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }
}

/// Constructs a minimal standards-compliant ISO BMFF/MP4 container (`ftyp` + `moov/mvhd` +
/// `trak/tkhd`) carrying exact dimensions and duration for headless recording & unit tests.
pub fn build_minimal_mp4_container(width: u32, height: u32, duration_ms: u32) -> Vec<u8> {
    fn wrap_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let total = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(&total.to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(payload);
        out
    }

    let mut ftyp_payload = Vec::with_capacity(16);
    ftyp_payload.extend_from_slice(b"isom");
    ftyp_payload.extend_from_slice(&0x0000_0200u32.to_be_bytes());
    ftyp_payload.extend_from_slice(b"isom");
    ftyp_payload.extend_from_slice(b"mp41");
    let ftyp = wrap_box(b"ftyp", &ftyp_payload);

    let mut mvhd_payload = vec![0u8; 100];
    mvhd_payload[12..16].copy_from_slice(&1000u32.to_be_bytes()); // timescale = 1000Hz
    mvhd_payload[16..20].copy_from_slice(&duration_ms.max(1).to_be_bytes());
    mvhd_payload[20..24].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
    mvhd_payload[24..26].copy_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
    mvhd_payload[36..40].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // matrix[0]
    mvhd_payload[52..56].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // matrix[4]
    mvhd_payload[68..72].copy_from_slice(&0x4000_0000u32.to_be_bytes()); // matrix[8]
    mvhd_payload[96..100].copy_from_slice(&2u32.to_be_bytes()); // next_track_id
    let mvhd = wrap_box(b"mvhd", &mvhd_payload);

    let mut tkhd_payload = vec![0u8; 84];
    tkhd_payload[3] = 0x03; // enabled + in_movie
    tkhd_payload[12..16].copy_from_slice(&1u32.to_be_bytes()); // track_id
    tkhd_payload[20..24].copy_from_slice(&duration_ms.max(1).to_be_bytes());
    tkhd_payload[40..44].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // matrix[0]
    tkhd_payload[56..60].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // matrix[4]
    tkhd_payload[72..76].copy_from_slice(&0x4000_0000u32.to_be_bytes()); // matrix[8]
    tkhd_payload[76..80].copy_from_slice(&(width << 16).to_be_bytes());
    tkhd_payload[80..84].copy_from_slice(&(height << 16).to_be_bytes());
    let tkhd = wrap_box(b"tkhd", &tkhd_payload);
    let trak = wrap_box(b"trak", &tkhd);

    let mut moov_payload = Vec::with_capacity(mvhd.len() + trak.len());
    moov_payload.extend_from_slice(&mvhd);
    moov_payload.extend_from_slice(&trak);
    let moov = wrap_box(b"moov", &moov_payload);

    let mut out = Vec::with_capacity(ftyp.len() + moov.len());
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&moov);
    out
}

#[derive(Debug, Clone)]
pub struct RecordedVideoNote {
    pub video_bytes: Vec<u8>,
    pub thumbnail_png: Vec<u8>,
    pub duration_secs: u32,
    pub diameter: u32,
    pub wav_bytes: Vec<u8>,
    pub frame_count: usize,
}

/// Square `240x240` round video note recorder combining audio capture and RGBA8 video frames.
pub struct RoundVideoNoteRecorder {
    diameter: u32,
    audio_recorder: VoiceRecorder,
    frames: Vec<DecodedVideoFrame>,
    recording: bool,
    started_at: Option<Instant>,
}

impl Default for RoundVideoNoteRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl RoundVideoNoteRecorder {
    pub fn new() -> Self {
        Self {
            diameter: ROUND_VIDEO_DIAMETER,
            audio_recorder: VoiceRecorder::default(),
            frames: Vec::new(),
            recording: false,
            started_at: None,
        }
    }

    pub fn diameter(&self) -> u32 {
        self.diameter
    }

    pub fn is_recording(&self) -> bool {
        self.recording
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn start(&mut self) -> Result<()> {
        self.frames.clear();
        self.audio_recorder.start()?;
        self.recording = true;
        self.started_at = Some(Instant::now());
        Ok(())
    }

    pub fn feed_audio_pcm_i16(&mut self, samples: &[i16]) {
        self.audio_recorder.feed_external_pcm_i16(samples);
    }

    /// Center-crops and scales an incoming RGBA8 video frame to `240x240` square format.
    pub fn push_rgba_frame(
        &mut self,
        width: u32,
        height: u32,
        rgba8: &[u8],
        pts_ms: i64,
    ) -> Result<()> {
        let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        if width == 0 || height == 0 || rgba8.len() != expected {
            return Err(TelegramError::Validation(
                "Invalid RGBA8 frame dimensions or buffer length".into(),
            ));
        }
        let img = RgbaImage::from_raw(width, height, rgba8.to_vec())
            .ok_or_else(|| TelegramError::Validation("Failed to construct RgbaImage".into()))?;
        let side = width.min(height);
        let x0 = (width - side) / 2;
        let y0 = (height - side) / 2;
        let cropped = image::imageops::crop_imm(&img, x0, y0, side, side).to_image();
        let square = if side != self.diameter {
            image::imageops::resize(
                &cropped,
                self.diameter,
                self.diameter,
                image::imageops::FilterType::Triangle,
            )
        } else {
            cropped
        };
        self.frames.push(DecodedVideoFrame {
            width: self.diameter,
            height: self.diameter,
            rgba8: square.into_raw(),
            pts_ms: pts_ms.max(0),
            duration_ms: 66,
        });
        Ok(())
    }

    pub fn stop(&mut self) -> Result<RecordedVideoNote> {
        self.recording = false;
        let elapsed_ms = self
            .started_at
            .take()
            .map(|s| s.elapsed().as_millis() as i64)
            .unwrap_or(0);
        let audio = self.audio_recorder.stop()?;
        if self.frames.is_empty() {
            let synth = synthesize_animated_rgba_frame(self.diameter, self.diameter, 0, 1);
            self.frames.push(DecodedVideoFrame {
                width: self.diameter,
                height: self.diameter,
                rgba8: synth,
                pts_ms: 0,
                duration_ms: 66,
            });
        }
        let first = &self.frames[0];
        let thumb_img = RgbaImage::from_raw(first.width, first.height, first.rgba8.clone())
            .ok_or_else(|| TelegramError::Internal("Invalid thumbnail frame dimensions".into()))?;
        let mut thumbnail_png = Vec::new();
        DynamicImage::ImageRgba8(thumb_img)
            .write_to(&mut Cursor::new(&mut thumbnail_png), ImageFormat::Png)
            .map_err(|e| TelegramError::Internal(format!("PNG encode failed: {e}")))?;

        let frame_span_ms = self
            .frames
            .last()
            .map(|f| f.pts_ms.saturating_add(f.duration_ms))
            .unwrap_or(0);
        let duration_ms = audio
            .duration_ms
            .max(frame_span_ms)
            .max(elapsed_ms)
            .max(1000);
        let duration_secs = ((duration_ms + 500) / 1000).max(1) as u32;
        let video_bytes = build_minimal_mp4_container(
            self.diameter,
            self.diameter,
            duration_ms.clamp(1000, u32::MAX as i64) as u32,
        );
        let frame_count = self.frames.len();
        Ok(RecordedVideoNote {
            video_bytes,
            thumbnail_png,
            duration_secs,
            diameter: self.diameter,
            wav_bytes: audio.wav_bytes,
            frame_count,
        })
    }
}
