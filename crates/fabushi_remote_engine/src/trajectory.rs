//! Structured CUA action trajectory recorder with bounded ring retention,
//! bounded before/after thumbnail encoding, JSON timeline export, and a shell-free
//! `ffmpeg` render command builder (with action zoom and idle fast-forward).

use crate::ax_platform::find_binary_on_path;
use crate::capture::{CapturedFrame, downscale_rgba_if_needed};
use crate::error::{EngineResult, RemoteEngineError};
use gpui_telegram_proto::{
    CuaTrajectoryDto, InputDeliveryMode, TrajectoryStepDto, VerifyOutcome, VerifyStateResultDto,
};
use image::{DynamicImage, ImageFormat, RgbaImage};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Default bounded step retention per trajectory.
pub const DEFAULT_MAX_STEPS_PER_TRAJECTORY: usize = 256;
/// Hard ceiling for steps retained in a single trajectory.
pub const MAX_STEPS_PER_TRAJECTORY_LIMIT: usize = 1024;
/// Default bounded number of concurrent trajectories kept in memory.
pub const DEFAULT_MAX_TRAJECTORIES: usize = 32;
/// Hard ceiling for concurrent trajectories kept in memory.
pub const MAX_TRAJECTORIES_LIMIT: usize = 128;
/// Default longest-edge pixel bound for before/after thumbnails.
pub const DEFAULT_THUMBNAIL_MAX_DIM: u32 = 480;
/// Default byte budget for a single base64-encoded before/after thumbnail (~96 KiB raw JPEG).
pub const DEFAULT_THUMBNAIL_MAX_BYTES: usize = 96 * 1024;
/// Hard ceiling for a single thumbnail raw byte budget (256 KiB).
pub const MAX_THUMBNAIL_BYTES_LIMIT: usize = 256 * 1024;

/// Configuration bounds for [`TrajectoryRecorder`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrajectoryRecorderConfig {
    pub max_trajectories: usize,
    pub max_steps_per_trajectory: usize,
    pub thumbnail_max_dim: u32,
    pub thumbnail_max_bytes: usize,
    pub capture_thumbnails: bool,
}

impl Default for TrajectoryRecorderConfig {
    fn default() -> Self {
        Self {
            max_trajectories: DEFAULT_MAX_TRAJECTORIES,
            max_steps_per_trajectory: DEFAULT_MAX_STEPS_PER_TRAJECTORY,
            thumbnail_max_dim: DEFAULT_THUMBNAIL_MAX_DIM,
            thumbnail_max_bytes: DEFAULT_THUMBNAIL_MAX_BYTES,
            capture_thumbnails: true,
        }
    }
}

impl TrajectoryRecorderConfig {
    pub fn clamped(mut self) -> Self {
        self.max_trajectories = self.max_trajectories.clamp(1, MAX_TRAJECTORIES_LIMIT);
        self.max_steps_per_trajectory = self
            .max_steps_per_trajectory
            .clamp(1, MAX_STEPS_PER_TRAJECTORY_LIMIT);
        self.thumbnail_max_dim = self.thumbnail_max_dim.clamp(96, 960);
        self.thumbnail_max_bytes = self
            .thumbnail_max_bytes
            .clamp(8 * 1024, MAX_THUMBNAIL_BYTES_LIMIT);
        self
    }
}

/// Input payload for recording a single CUA action step into [`TrajectoryRecorder`].
#[derive(Debug, Clone, Default)]
pub struct RecordStepInput {
    pub timestamp_ms: Option<i64>,
    pub action_name: String,
    pub target_summary: String,
    pub cursor_x: Option<i32>,
    pub cursor_y: Option<i32>,
    /// Optional normalized `[0.0, 1.0]` cursor position within the captured target frame so
    /// click markers land accurately even after downscaling Retina captures into thumbnails.
    pub cursor_nx: Option<f32>,
    pub cursor_ny: Option<f32>,
    pub delivery_mode: InputDeliveryMode,
    pub before_frame: Option<CapturedFrame>,
    pub after_frame: Option<CapturedFrame>,
    pub before_frame_b64: Option<String>,
    pub after_frame_b64: Option<String>,
    pub verify_passed: Option<bool>,
    pub verify_summary: Option<String>,
    pub duration_ms: u64,
}

/// Honest `ffmpeg` availability probe result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FfmpegAvailability {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limitation: Option<String>,
}

/// Honestly probes whether `ffmpeg` exists on `PATH` without spawning a shell.
pub fn probe_ffmpeg_availability() -> FfmpegAvailability {
    match find_binary_on_path("ffmpeg") {
        Some(path) => FfmpegAvailability {
            available: true,
            binary_path: Some(path),
            limitation: None,
        },
        None => FfmpegAvailability {
            available: false,
            binary_path: None,
            limitation: Some(
                "ffmpeg binary not found on PATH; JSON trajectory timeline export remains available"
                    .to_string(),
            ),
        },
    }
}

/// Options controlling shell-free `ffmpeg` trajectory video rendering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FfmpegRenderOptions {
    pub fps: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub action_zoom: bool,
    pub action_zoom_factor: f32,
    pub idle_fast_forward: bool,
    pub idle_speed_multiplier: f32,
    pub max_idle_gap_ms: u64,
    pub crf: u8,
}

impl Default for FfmpegRenderOptions {
    fn default() -> Self {
        Self {
            fps: 15,
            output_width: 1280,
            output_height: 720,
            action_zoom: true,
            action_zoom_factor: 1.35,
            idle_fast_forward: true,
            idle_speed_multiplier: 4.0,
            max_idle_gap_ms: 1_500,
            crf: 23,
        }
    }
}

impl FfmpegRenderOptions {
    pub fn clamped(&self) -> Self {
        let mut w = self.output_width.clamp(320, 3840);
        let mut h = self.output_height.clamp(240, 2160);
        // libx264 yuv420p requires even dimensions.
        if w % 2 != 0 {
            w -= 1;
        }
        if h % 2 != 0 {
            h -= 1;
        }
        Self {
            fps: self.fps.clamp(1, 60),
            output_width: w,
            output_height: h,
            action_zoom: self.action_zoom,
            action_zoom_factor: if self.action_zoom_factor.is_finite() {
                self.action_zoom_factor.clamp(1.0, 3.0)
            } else {
                1.35
            },
            idle_fast_forward: self.idle_fast_forward,
            idle_speed_multiplier: if self.idle_speed_multiplier.is_finite() {
                self.idle_speed_multiplier.clamp(1.0, 16.0)
            } else {
                4.0
            },
            max_idle_gap_ms: self.max_idle_gap_ms.clamp(250, 10_000),
            crf: self.crf.clamp(16, 35),
        }
    }
}

/// Cubic-bezier easing function (CSS-style) used for smooth camera zoom-in/zoom-out curves
/// in trajectory video exports (Newton-Raphson + bisection solver).
pub fn cubic_bezier_ease(x1: f64, y1: f64, x2: f64, y2: f64, t: f64) -> f64 {
    let target_x = t.clamp(0.0, 1.0);
    let sample_x = |s: f64| {
        let u = 1.0 - s;
        3.0 * x1 * u * u * s + 3.0 * x2 * u * s * s + s * s * s
    };
    let sample_dx = |s: f64| {
        let u = 1.0 - s;
        3.0 * x1 * u * u + 6.0 * (x2 - x1) * u * s + 3.0 * (1.0 - x2) * s * s
    };
    let sample_y = |s: f64| {
        let u = 1.0 - s;
        3.0 * y1 * u * u * s + 3.0 * y2 * u * s * s + s * s * s
    };
    let mut s = target_x;
    for _ in 0..8 {
        let err = sample_x(s) - target_x;
        if err.abs() < 1e-6 {
            return sample_y(s).clamp(0.0, 1.0);
        }
        let d = sample_dx(s);
        if d.abs() < 1e-6 {
            break;
        }
        s = (s - err / d).clamp(0.0, 1.0);
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..16 {
        let mid = 0.5 * (lo + hi);
        if sample_x(mid) < target_x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    sample_y(0.5 * (lo + hi)).clamp(0.0, 1.0)
}

/// Real-speed pre-turn lead-in kept before each action turn during fast-forward planning (ms).
pub const FAST_FORWARD_PRE_TURN_MS: f64 = 300.0;
/// Real-speed post-turn settle window kept after each action turn (ms).
pub const FAST_FORWARD_POST_TURN_MS: f64 = 1500.0;
/// Output length of one squeezed idle skip stretch (ms).
pub const FAST_FORWARD_SKIP_OUTPUT_MS: f64 = 600.0;
/// Minimum idle stretch eligible for squeezing into a labeled fast-forward skip (ms).
pub const FAST_FORWARD_MIN_SKIP_MS: f64 = 1000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FastForwardSegmentKind {
    RealTime,
    Skip,
}

/// One contiguous time span in a `recording_fast_forward` export plan.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FastForwardSegment {
    pub kind: FastForwardSegmentKind,
    pub start_ms: f64,
    pub end_ms: f64,
    pub output_ms: f64,
}

/// Computes a `recording_fast_forward` timeline plan over recorded trajectory steps:
/// keeps 300ms pre-turn lead-in + 1500ms post-turn settle at real speed and squeezes
/// idle gaps longer than 1000ms into 600ms labeled fast-forward skips.
pub fn plan_recording_fast_forward(
    steps: &[TrajectoryStepDto],
    total_duration_ms: f64,
) -> Vec<FastForwardSegment> {
    if steps.is_empty() || total_duration_ms <= 0.0 {
        return Vec::new();
    }
    let origin_ms = steps.first().map(|s| s.timestamp_ms).unwrap_or(0);
    let mut windows: Vec<(f64, f64)> = steps
        .iter()
        .map(|s| {
            let rel = (s.timestamp_ms.saturating_sub(origin_ms)) as f64;
            let start = (rel - FAST_FORWARD_PRE_TURN_MS).max(0.0);
            let end = (rel + (s.duration_ms as f64) + FAST_FORWARD_POST_TURN_MS).min(total_duration_ms);
            (start, end.max(start))
        })
        .collect();
    windows.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (s, e) in windows {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 + FAST_FORWARD_MIN_SKIP_MS {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }

    let mut out = Vec::new();
    let mut cursor = 0.0f64;
    for (s, e) in merged {
        if s - cursor > FAST_FORWARD_MIN_SKIP_MS {
            out.push(FastForwardSegment {
                kind: FastForwardSegmentKind::Skip,
                start_ms: cursor,
                end_ms: s,
                output_ms: FAST_FORWARD_SKIP_OUTPUT_MS,
            });
            cursor = s;
        }
        if e > cursor {
            out.push(FastForwardSegment {
                kind: FastForwardSegmentKind::RealTime,
                start_ms: cursor,
                end_ms: e,
                output_ms: e - cursor,
            });
            cursor = e;
        }
    }
    if total_duration_ms - cursor > FAST_FORWARD_MIN_SKIP_MS {
        out.push(FastForwardSegment {
            kind: FastForwardSegmentKind::Skip,
            start_ms: cursor,
            end_ms: total_duration_ms,
            output_ms: FAST_FORWARD_SKIP_OUTPUT_MS,
        });
    } else if total_duration_ms > cursor {
        out.push(FastForwardSegment {
            kind: FastForwardSegmentKind::RealTime,
            start_ms: cursor,
            end_ms: total_duration_ms,
            output_ms: total_duration_ms - cursor,
        });
    }
    out
}

/// Builds a strictly shell-free `ffmpeg` argv vector for rendering a trajectory timeline into MP4,
/// applying optional cubic-bezier action-cursor zoom (`zoompan`) and idle fast-forward (`setpts`)
/// filters.
///
/// Callers execute the returned args directly with `std::process::Command::new(ffmpeg_path).args(args)`
/// — NEVER via `sh -c` or `cmd /C`.
pub fn build_ffmpeg_trajectory_args(
    input_concat_manifest: &Path,
    output_mp4: &Path,
    steps: &[TrajectoryStepDto],
    options: &FfmpegRenderOptions,
) -> EngineResult<Vec<String>> {
    let manifest_str = validate_argv_path(input_concat_manifest, "input_concat_manifest")?;
    let output_str = validate_argv_path(output_mp4, "output_mp4")?;
    let opts = options.clamped();

    let mut vf_parts: Vec<String> = vec![format!(
        "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:black",
        w = opts.output_width,
        h = opts.output_height
    )];

    if opts.action_zoom && opts.action_zoom_factor > 1.01 {
        let focus = compute_action_focus_anchor(steps, opts.output_width, opts.output_height);
        if let Some((fx, fy)) = focus {
            // Smooth cubic-eased zoom-in ramp over the opening frames toward the action anchor.
            let ease_mid = cubic_bezier_ease(0.22, 1.0, 0.36, 1.0, 0.5);
            let z_delta = (f64::from(opts.action_zoom_factor) - 1.0).max(0.05);
            let z_expr = format!(
                "min({z:.2},1+{z_delta:.3}*min(1,on/{ramp})*{ease:.2})",
                z = opts.action_zoom_factor,
                z_delta = z_delta,
                ramp = (opts.fps.max(1) / 2).max(1),
                ease = (ease_mid / 0.5).clamp(1.0, 1.6),
            );
            vf_parts.push(format!(
                "zoompan=z='{z_expr}':x='max(0,min(iw-iw/zoom,{fx}-iw/zoom/2))':y='max(0,min(ih-ih/zoom,{fy}-ih/zoom/2))':d=1:s={w}x{h}:fps={fps}",
                fx = fx,
                fy = fy,
                w = opts.output_width,
                h = opts.output_height,
                fps = opts.fps
            ));
        }
    }

    if opts.idle_fast_forward && opts.idle_speed_multiplier > 1.01 {
        vf_parts.push(format!("setpts=PTS/{:.2}", opts.idle_speed_multiplier));
    }

    let vf_graph = vf_parts.join(",");

    Ok(vec![
        "-y".to_string(),
        "-f".to_string(),
        "concat".to_string(),
        "-safe".to_string(),
        "0".to_string(),
        "-i".to_string(),
        manifest_str,
        "-vf".to_string(),
        vf_graph,
        "-c:v".to_string(),
        "libx264".to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "-r".to_string(),
        opts.fps.to_string(),
        "-crf".to_string(),
        opts.crf.to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        output_str,
    ])
}

/// Builds an `ffconcat version 1.0` manifest from `(frame_path, duration_ms)` pairs,
/// applying bounded idle fast-forward compression when `options.idle_fast_forward` is enabled.
pub fn build_ffmpeg_concat_manifest(
    frame_entries: &[(PathBuf, u64)],
    options: &FfmpegRenderOptions,
) -> EngineResult<String> {
    if frame_entries.is_empty() {
        return Err(RemoteEngineError::InvalidArgument(
            "cannot build ffmpeg concat manifest from zero frames".to_string(),
        ));
    }
    let opts = options.clamped();
    let mut out = String::from("ffconcat version 1.0\n");
    let mut last_escaped = String::new();

    for (path, raw_duration_ms) in frame_entries {
        let p = validate_argv_path(path, "frame_path")?;
        let escaped = p.replace('\'', "'\\''");
        let effective_ms = if opts.idle_fast_forward && *raw_duration_ms > opts.max_idle_gap_ms {
            let excess = raw_duration_ms.saturating_sub(opts.max_idle_gap_ms);
            let compressed_excess =
                ((excess as f64) / f64::from(opts.idle_speed_multiplier)).round() as u64;
            opts.max_idle_gap_ms
                .saturating_add(compressed_excess)
                .max(40)
        } else {
            (*raw_duration_ms).max(40)
        };
        let duration_secs = (effective_ms as f64) / 1000.0;
        out.push_str(&format!("file '{escaped}'\n"));
        out.push_str(&format!("duration {duration_secs:.3}\n"));
        last_escaped = escaped;
    }

    // ffmpeg concat demuxer requires repeating the final file line so its duration is honored.
    out.push_str(&format!("file '{last_escaped}'\n"));
    Ok(out)
}

fn validate_argv_path(path: &Path, label: &str) -> EngineResult<String> {
    let s = path
        .to_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            RemoteEngineError::InvalidArgument(format!("{label} must be a non-empty valid UTF-8 path"))
        })?;
    if s.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        return Err(RemoteEngineError::InvalidArgument(format!(
            "{label} contains forbidden control characters"
        )));
    }
    Ok(s.to_string())
}

fn compute_action_focus_anchor(
    steps: &[TrajectoryStepDto],
    out_w: u32,
    out_h: u32,
) -> Option<(u32, u32)> {
    let mut sum_x = 0i64;
    let mut sum_y = 0i64;
    let mut count = 0i64;
    for step in steps {
        if let (Some(x), Some(y)) = (step.cursor_x, step.cursor_y) {
            sum_x = sum_x.saturating_add(i64::from(x.max(0)));
            sum_y = sum_y.saturating_add(i64::from(y.max(0)));
            count += 1;
        }
    }
    if count == 0 {
        return None;
    }
    let avg_x = ((sum_x / count) as u32).min(out_w.saturating_sub(1));
    let avg_y = ((sum_y / count) as u32).min(out_h.saturating_sub(1));
    Some((avg_x, avg_y))
}

/// Encodes a [`CapturedFrame`] into a strictly bounded base64 JPEG thumbnail.
pub fn encode_bounded_thumbnail_b64(
    frame: &CapturedFrame,
    max_dim: u32,
    max_bytes: usize,
) -> Option<String> {
    let rgba = decode_captured_frame_to_rgba(frame)?;
    encode_bounded_rgba_thumbnail_b64(&rgba, max_dim, max_bytes)
}

/// Encodes an [`RgbaImage`] into a strictly bounded base64 JPEG thumbnail.
pub fn encode_bounded_rgba_thumbnail_b64(
    rgba: &RgbaImage,
    max_dim: u32,
    max_bytes: usize,
) -> Option<String> {
    if rgba.width() == 0 || rgba.height() == 0 {
        return None;
    }
    let cap = max_bytes.clamp(8 * 1024, MAX_THUMBNAIL_BYTES_LIMIT);
    let mut dim = max_dim.clamp(96, 960);

    for attempt in 0..3u8 {
        let scaled = downscale_rgba_if_needed(rgba.clone(), Some(dim), Some(dim));
        let rgb = DynamicImage::ImageRgba8(scaled).to_rgb8();
        let quality = match attempt {
            0 => 68u8,
            1 => 46u8,
            _ => 30u8,
        };
        let mut buf = Cursor::new(Vec::new());
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality);
        if enc.encode_image(&rgb).is_ok() {
            let bytes = buf.into_inner();
            if bytes.len() <= cap {
                use base64::Engine as _;
                return Some(base64::engine::general_purpose::STANDARD.encode(&bytes));
            }
        }
        dim = (dim / 2).max(96);
    }
    None
}

fn decode_captured_frame_to_rgba(frame: &CapturedFrame) -> Option<RgbaImage> {
    if frame.data.is_empty() || frame.width == 0 || frame.height == 0 {
        return None;
    }
    if frame.mime_type == "application/octet-stream" {
        let expected = (frame.width as usize)
            .checked_mul(frame.height as usize)
            .and_then(|n| n.checked_mul(4))?;
        if frame.data.len() != expected {
            return None;
        }
        let mut rgba = vec![0u8; expected];
        for (src, dst) in frame.data.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
        return RgbaImage::from_raw(frame.width, frame.height, rgba);
    }
    let fmt = match frame.mime_type.as_str() {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" => Some(ImageFormat::Jpeg),
        _ => None,
    };
    let img = match fmt {
        Some(f) => image::load_from_memory_with_format(&frame.data, f).ok()?,
        None => image::load_from_memory(&frame.data).ok()?,
    };
    Some(img.to_rgba8())
}

fn decode_b64_image_to_rgba(raw: &str) -> Option<RgbaImage> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean = trimmed
        .strip_prefix("data:image/")
        .and_then(|rest| rest.split_once(',').map(|(_, b)| b.trim()))
        .unwrap_or(trimmed);
    if clean.is_empty() || clean.len() > 12 * 1024 * 1024 {
        return None;
    }
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(clean)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(clean))
        .ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    Some(img.to_rgba8())
}

fn clamp_preencoded_b64(
    raw: Option<String>,
    max_dim: u32,
    max_raw_bytes: usize,
) -> Option<String> {
    let s = raw?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean = trimmed
        .strip_prefix("data:image/")
        .and_then(|rest| rest.split_once(',').map(|(_, b)| b.trim()))
        .unwrap_or(trimmed);
    if clean.is_empty() {
        return None;
    }
    // Base64 expands raw bytes by ~4/3; cap strictly so caller cannot inject unbounded strings.
    let max_b64_chars = (max_raw_bytes.saturating_mul(4) / 3).saturating_add(16);
    if clean.len() <= max_b64_chars {
        return Some(clean.to_string());
    }
    // Oversized valid screenshot (e.g. full-res post_frame_data_url): downscale & re-encode cleanly
    // instead of silently dropping the replay frame.
    let rgba = decode_b64_image_to_rgba(clean)?;
    encode_bounded_rgba_thumbnail_b64(&rgba, max_dim, max_raw_bytes)
}

#[derive(Debug, Clone)]
struct TrajectoryRecord {
    trajectory_id: String,
    chat_id: Option<u64>,
    node_id: String,
    title: String,
    started_at_ms: i64,
    ended_at_ms: Option<i64>,
    next_step_index: u32,
    steps: VecDeque<TrajectoryStepDto>,
}

impl TrajectoryRecord {
    fn to_dto(&self, ffmpeg_available: bool) -> CuaTrajectoryDto {
        CuaTrajectoryDto {
            trajectory_id: self.trajectory_id.clone(),
            chat_id: self.chat_id,
            node_id: self.node_id.clone(),
            title: self.title.clone(),
            started_at_ms: self.started_at_ms,
            ended_at_ms: self.ended_at_ms,
            steps: self.steps.iter().cloned().collect(),
            ffmpeg_render_available: ffmpeg_available,
        }
    }
}

struct RecorderInner {
    order: VecDeque<String>,
    trajectories: HashMap<String, TrajectoryRecord>,
}

/// Bounded in-memory recorder of structured CUA action trajectories with JSON export and
/// `ffmpeg` timeline argument generation.
pub struct TrajectoryRecorder {
    config: RwLock<TrajectoryRecorderConfig>,
    capture_thumbnails: AtomicBool,
    ffmpeg_available: bool,
    inner: RwLock<RecorderInner>,
}

impl std::fmt::Debug for TrajectoryRecorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrajectoryRecorder")
            .field("config", &*self.config.read())
            .field("ffmpeg_available", &self.ffmpeg_available)
            .field("trajectory_count", &self.inner.read().trajectories.len())
            .finish()
    }
}

impl Default for TrajectoryRecorder {
    fn default() -> Self {
        Self::new()
    }
}

/// Renders a high-contrast red click-target crosshair and concentric ring onto a copy of `rgba`
/// at `(cursor_x, cursor_y)` (clamped strictly inside image dimensions so edge clicks stay visible).
pub fn render_click_marker_rgba(rgba: &RgbaImage, cursor_x: i32, cursor_y: i32) -> RgbaImage {
    let mut out = rgba.clone();
    let (w, h) = (out.width() as i32, out.height() as i32);
    if w <= 0 || h <= 0 {
        return out;
    }
    let cx = cursor_x.clamp(0, w - 1);
    let cy = cursor_y.clamp(0, h - 1);
    let radius = 14i32;

    for dy in -(radius + 2)..=(radius + 2) {
        for dx in -(radius + 2)..=(radius + 2) {
            let px = cx + dx;
            let py = cy + dy;
            if px < 0 || py < 0 || px >= w || py >= h {
                continue;
            }
            let dist = ((dx * dx + dy * dy) as f32).sqrt();
            let on_outer_ring = (dist - radius as f32).abs() <= 1.6;
            let on_inner_dot = dist <= 3.2;
            let on_crosshair =
                (dx.abs() <= 1 && dy.abs() <= radius + 1 && dy.abs() >= 5)
                    || (dy.abs() <= 1 && dx.abs() <= radius + 1 && dx.abs() >= 5);
            if on_outer_ring || on_inner_dot || on_crosshair {
                out.put_pixel(px as u32, py as u32, image::Rgba([239, 68, 68, 255]));
            } else if (dist - (radius as f32 + 2.0)).abs() <= 1.0 {
                out.put_pixel(px as u32, py as u32, image::Rgba([255, 255, 255, 220]));
            }
        }
    }
    out
}

fn is_click_trajectory_action(action: &str) -> bool {
    let low = action.trim().to_ascii_lowercase();
    low.contains("click") || low == "press" || low == "tap" || low == "focus_and_type"
}

impl TrajectoryRecorder {
    pub fn new() -> Self {
        Self::with_config(TrajectoryRecorderConfig::default())
    }

    pub fn with_config(config: TrajectoryRecorderConfig) -> Self {
        let clamped = config.clamped();
        let capture_thumbnails = clamped.capture_thumbnails;
        let ffmpeg_available = probe_ffmpeg_availability().available;
        Self {
            config: RwLock::new(clamped),
            capture_thumbnails: AtomicBool::new(capture_thumbnails),
            ffmpeg_available,
            inner: RwLock::new(RecorderInner {
                order: VecDeque::new(),
                trajectories: HashMap::new(),
            }),
        }
    }

    pub fn config(&self) -> TrajectoryRecorderConfig {
        let mut cfg = self.config.read().clone();
        cfg.capture_thumbnails = self.capture_thumbnails.load(Ordering::Acquire);
        cfg
    }

    pub fn ffmpeg_render_available(&self) -> bool {
        self.ffmpeg_available
    }

    pub fn capture_thumbnails_enabled(&self) -> bool {
        self.capture_thumbnails.load(Ordering::Acquire)
    }

    pub fn set_capture_thumbnails(&self, enabled: bool) {
        self.capture_thumbnails.store(enabled, Ordering::Release);
        self.config.write().capture_thumbnails = enabled;
    }

    /// Starts (or resets) a named trajectory record, evicting the oldest trajectory when full.
    pub fn start_trajectory(
        &self,
        trajectory_id: impl Into<String>,
        chat_id: Option<u64>,
        node_id: impl Into<String>,
        title: impl Into<String>,
    ) -> EngineResult<CuaTrajectoryDto> {
        let tid = trajectory_id.into().trim().to_string();
        if tid.is_empty() {
            return Err(RemoteEngineError::InvalidArgument(
                "trajectory_id must not be empty".to_string(),
            ));
        }
        let now = chrono::Utc::now().timestamp_millis();
        let max_trajectories = self.config.read().max_trajectories;
        let record = TrajectoryRecord {
            trajectory_id: tid.clone(),
            chat_id,
            node_id: node_id.into(),
            title: title.into(),
            started_at_ms: now,
            ended_at_ms: None,
            next_step_index: 0,
            steps: VecDeque::new(),
        };

        let mut guard = self.inner.write();
        if guard.trajectories.contains_key(&tid) {
            guard.order.retain(|id| id != &tid);
        }
        while guard.trajectories.len() >= max_trajectories {
            if let Some(evicted) = guard.order.pop_front() {
                guard.trajectories.remove(&evicted);
            } else {
                break;
            }
        }
        let dto = record.to_dto(self.ffmpeg_available);
        guard.order.push_back(tid.clone());
        guard.trajectories.insert(tid, record);
        Ok(dto)
    }

    /// Appends a single CUA action step to `trajectory_id` (creating the trajectory lazily if absent)
    /// while enforcing bounded per-trajectory step ring retention and thumbnail size ceilings.
    pub fn record_step(
        &self,
        trajectory_id: &str,
        input: RecordStepInput,
    ) -> EngineResult<TrajectoryStepDto> {
        let tid = trajectory_id.trim();
        if tid.is_empty() {
            return Err(RemoteEngineError::InvalidArgument(
                "trajectory_id must not be empty when recording a step".to_string(),
            ));
        }
        let action_name = input.action_name.trim().to_string();
        if action_name.is_empty() {
            return Err(RemoteEngineError::InvalidArgument(
                "trajectory step action_name must not be empty".to_string(),
            ));
        }

        let cfg = self.config();
        let before_b64 = input
            .before_frame
            .as_ref()
            .and_then(|f| {
                encode_bounded_thumbnail_b64(f, cfg.thumbnail_max_dim, cfg.thumbnail_max_bytes)
            })
            .or_else(|| {
                clamp_preencoded_b64(
                    input.before_frame_b64.clone(),
                    cfg.thumbnail_max_dim,
                    cfg.thumbnail_max_bytes,
                )
            });
        let after_b64 = input
            .after_frame
            .as_ref()
            .and_then(|f| {
                encode_bounded_thumbnail_b64(f, cfg.thumbnail_max_dim, cfg.thumbnail_max_bytes)
            })
            .or_else(|| {
                clamp_preencoded_b64(
                    input.after_frame_b64.clone(),
                    cfg.thumbnail_max_dim,
                    cfg.thumbnail_max_bytes,
                )
            });
        let click_marker_b64 = if is_click_trajectory_action(&action_name) {
            let base_rgba = input
                .before_frame
                .as_ref()
                .and_then(decode_captured_frame_to_rgba)
                .or_else(|| before_b64.as_deref().and_then(decode_b64_image_to_rgba))
                .or_else(|| input.after_frame.as_ref().and_then(decode_captured_frame_to_rgba))
                .or_else(|| after_b64.as_deref().and_then(decode_b64_image_to_rgba));
            if let Some(rgba) = base_rgba {
                let marker_xy = match (input.cursor_nx, input.cursor_ny) {
                    (Some(nx), Some(ny))
                        if nx.is_finite()
                            && ny.is_finite()
                            && (0.0..=1.0).contains(&nx)
                            && (0.0..=1.0).contains(&ny)
                            && (nx > 0.0 || ny > 0.0) =>
                    {
                        Some((
                            (nx * rgba.width().saturating_sub(1) as f32).round() as i32,
                            (ny * rgba.height().saturating_sub(1) as f32).round() as i32,
                        ))
                    }
                    _ => input.cursor_x.zip(input.cursor_y),
                };
                marker_xy.and_then(|(cx, cy)| {
                    let marked = render_click_marker_rgba(&rgba, cx, cy);
                    encode_bounded_rgba_thumbnail_b64(
                        &marked,
                        cfg.thumbnail_max_dim,
                        cfg.thumbnail_max_bytes,
                    )
                })
            } else {
                None
            }
        } else {
            None
        };

        let ts = input
            .timestamp_ms
            .filter(|&t| t > 0)
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());

        let mut guard = self.inner.write();
        if !guard.trajectories.contains_key(tid) {
            while guard.trajectories.len() >= cfg.max_trajectories {
                if let Some(evicted) = guard.order.pop_front() {
                    guard.trajectories.remove(&evicted);
                } else {
                    break;
                }
            }
            guard.order.push_back(tid.to_string());
            guard.trajectories.insert(
                tid.to_string(),
                TrajectoryRecord {
                    trajectory_id: tid.to_string(),
                    chat_id: None,
                    node_id: "local".to_string(),
                    title: format!("CUA Session {tid}"),
                    started_at_ms: ts,
                    ended_at_ms: None,
                    next_step_index: 0,
                    steps: VecDeque::new(),
                },
            );
        }

        let rec = guard
            .trajectories
            .get_mut(tid)
            .ok_or_else(|| RemoteEngineError::Other("trajectory missing after insert".to_string()))?;

        let step_index = rec.next_step_index;
        rec.next_step_index = rec.next_step_index.saturating_add(1);
        let step = TrajectoryStepDto {
            step_index,
            timestamp_ms: ts,
            action_name,
            target_summary: input.target_summary,
            cursor_x: input.cursor_x,
            cursor_y: input.cursor_y,
            delivery_mode: input.delivery_mode,
            before_frame_b64: before_b64,
            after_frame_b64: after_b64,
            click_marker_frame_b64: click_marker_b64,
            verify_passed: input.verify_passed,
            verify_summary: input.verify_summary,
            duration_ms: input.duration_ms,
        };

        while rec.steps.len() >= cfg.max_steps_per_trajectory {
            let _ = rec.steps.pop_front();
        }
        rec.steps.push_back(step.clone());
        Ok(step)
    }

    /// Attaches a tri-state `verify_state` result onto the specified step (or the most recent step).
    pub fn attach_verify_result(
        &self,
        trajectory_id: &str,
        step_index: Option<u32>,
        verify: &VerifyStateResultDto,
    ) -> bool {
        let mut guard = self.inner.write();
        let Some(rec) = guard.trajectories.get_mut(trajectory_id.trim()) else {
            return false;
        };
        let target_step = match step_index {
            Some(idx) => rec.steps.iter_mut().find(|s| s.step_index == idx),
            None => rec.steps.back_mut(),
        };
        let Some(step) = target_step else {
            return false;
        };

        let (passed, outcome_label) = match verify.outcome {
            VerifyOutcome::Satisfied => (Some(true), "satisfied"),
            VerifyOutcome::Unsatisfied => (Some(false), "unsatisfied"),
            VerifyOutcome::Unknown => (None, "unknown"),
        };
        step.verify_passed = passed;
        step.verify_summary = Some(format!(
            "{outcome_label} ({} predicates, {} stable samples, {}ms)",
            verify.predicates.len(),
            verify.stable_samples_observed,
            verify.elapsed_ms
        ));
        true
    }

    /// Marks `trajectory_id` finished with the current timestamp and returns its snapshot DTO.
    pub fn finish_trajectory(&self, trajectory_id: &str) -> Option<CuaTrajectoryDto> {
        let mut guard = self.inner.write();
        let rec = guard.trajectories.get_mut(trajectory_id.trim())?;
        rec.ended_at_ms = Some(chrono::Utc::now().timestamp_millis());
        Some(rec.to_dto(self.ffmpeg_available))
    }

    /// Returns a cloned snapshot DTO of `trajectory_id`.
    pub fn get_trajectory(&self, trajectory_id: &str) -> Option<CuaTrajectoryDto> {
        self.inner
            .read()
            .trajectories
            .get(trajectory_id.trim())
            .map(|r| r.to_dto(self.ffmpeg_available))
    }

    /// Lists all retained trajectories in deterministic order (`started_at_ms`, `trajectory_id`).
    pub fn list_trajectories(&self) -> Vec<CuaTrajectoryDto> {
        let mut list: Vec<CuaTrajectoryDto> = self
            .inner
            .read()
            .trajectories
            .values()
            .map(|r| r.to_dto(self.ffmpeg_available))
            .collect();
        list.sort_by(|a, b| {
            a.started_at_ms
                .cmp(&b.started_at_ms)
                .then_with(|| a.trajectory_id.cmp(&b.trajectory_id))
        });
        list
    }

    /// Exports `trajectory_id` as a structured JSON timeline document.
    pub fn export_timeline_json(&self, trajectory_id: &str) -> EngineResult<String> {
        let dto = self.get_trajectory(trajectory_id).ok_or_else(|| {
            RemoteEngineError::NotFound(format!("trajectory '{trajectory_id}' not found"))
        })?;
        serde_json::to_string_pretty(&dto)
            .map_err(|e| RemoteEngineError::Other(format!("trajectory JSON export failed: {e}")))
    }

    pub fn clear_trajectory(&self, trajectory_id: &str) -> bool {
        let tid = trajectory_id.trim();
        let mut guard = self.inner.write();
        guard.order.retain(|id| id != tid);
        guard.trajectories.remove(tid).is_some()
    }

    pub fn clear_all(&self) {
        let mut guard = self.inner.write();
        guard.order.clear();
        guard.trajectories.clear();
    }

    pub fn trajectory_count(&self) -> usize {
        self.inner.read().trajectories.len()
    }
}
