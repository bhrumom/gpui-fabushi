//! Real measured streaming telemetry, adaptive pacing, auto-reconnect backoff, and formatting helpers.

use std::collections::VecDeque;

use gpui_telegram_proto::remote_control_contracts::{
    FileTransferStatus, StreamCodec, StreamQuality,
};
use gpui_telegram_proto::{ComputerNodeKind, TailnetRelayMode};

/// Connection & auto-reconnect state machine for an active remote desktop session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamConnectionState {
    Connecting,
    Connected,
    Reconnecting {
        attempt: u32,
        next_retry_ms: u64,
        last_error: String,
    },
    Disconnected {
        reason: Option<String>,
    },
}

impl Default for StreamConnectionState {
    fn default() -> Self {
        Self::Connecting
    }
}

impl StreamConnectionState {
    /// Computes exponential reconnect backoff: 1s -> 2s -> 4s -> 8s (capped at 8s).
    pub fn backoff_delay_ms(attempt: u32) -> u64 {
        let shift = attempt.saturating_sub(1).min(3);
        (1_000u64 << shift).min(8_000)
    }

    pub fn is_connected(&self) -> bool {
        matches!(self, Self::Connected)
    }

    pub fn is_reconnecting(&self) -> bool {
        matches!(self, Self::Reconnecting { .. })
    }
}

#[derive(Debug, Clone, Copy)]
struct FrameSample {
    timestamp_ms: u64,
    payload_bytes: usize,
    changed: bool,
}

/// Real measured streaming telemetry tracked strictly from delivered frames and RTTs.
#[derive(Debug, Clone)]
pub struct MeasuredStreamTelemetry {
    pub measured_fps: u32,
    pub rtt_ms: u32,
    pub bitrate_kbps: u32,
    pub encode_ms: u32,
    pub decode_ms: u32,
    pub packet_loss_pct: f32,
    pub codec: String,
    pub relay_mode: String,
    pub width: u32,
    pub height: u32,
    pub last_frame_hash: Option<u64>,
    pub unchanged_streak: u32,
    pub total_frames: u64,
    pub skipped_unchanged_frames: u64,
    samples: VecDeque<FrameSample>,
}

impl Default for MeasuredStreamTelemetry {
    fn default() -> Self {
        Self {
            measured_fps: 0,
            rtt_ms: 0,
            bitrate_kbps: 0,
            encode_ms: 0,
            decode_ms: 0,
            packet_loss_pct: 0.0,
            codec: "JPEG".to_string(),
            relay_mode: "Live".to_string(),
            width: 0,
            height: 0,
            last_frame_hash: None,
            unchanged_streak: 0,
            total_frames: 0,
            skipped_unchanged_frames: 0,
            samples: VecDeque::with_capacity(64),
        }
    }
}

impl MeasuredStreamTelemetry {
    pub fn reset(&mut self) {
        self.measured_fps = 0;
        self.rtt_ms = 0;
        self.bitrate_kbps = 0;
        self.encode_ms = 0;
        self.decode_ms = 0;
        self.packet_loss_pct = 0.0;
        self.last_frame_hash = None;
        self.unchanged_streak = 0;
        self.samples.clear();
    }

    pub fn set_relay_mode_from_tailnet(&mut self, mode: Option<TailnetRelayMode>, is_local: bool) {
        self.relay_mode = if is_local {
            "Local".to_string()
        } else {
            match mode {
                Some(TailnetRelayMode::DirectUdp) => "P2P".to_string(),
                Some(TailnetRelayMode::DerpRelay) => "DERP".to_string(),
                Some(TailnetRelayMode::HttpFallback) => "HTTP".to_string(),
                Some(TailnetRelayMode::Offline) | None => "Relay".to_string(),
            }
        };
    }

    /// Records a completed frame poll / push sample and recalculates rolling FPS, RTT, and bitrate.
    #[allow(clippy::too_many_arguments)]
    pub fn record_frame(
        &mut self,
        payload_bytes: usize,
        rtt_ms: u32,
        encode_ms: u32,
        decode_ms: u32,
        unchanged: bool,
        codec: &str,
        width: u32,
        height: u32,
        frame_hash: Option<u64>,
        now_ms: u64,
    ) {
        self.total_frames = self.total_frames.saturating_add(1);
        if unchanged {
            self.unchanged_streak = self.unchanged_streak.saturating_add(1);
            self.skipped_unchanged_frames = self.skipped_unchanged_frames.saturating_add(1);
        } else {
            self.unchanged_streak = 0;
        }
        if let Some(h) = frame_hash {
            self.last_frame_hash = Some(h);
        }
        if !codec.trim().is_empty() {
            self.codec = codec.trim().to_ascii_uppercase();
        }
        if width > 0 && height > 0 {
            self.width = width;
            self.height = height;
        }
        if rtt_ms > 0 {
            self.rtt_ms = if self.rtt_ms == 0 {
                rtt_ms
            } else {
                ((self.rtt_ms as u64 * 3 + rtt_ms as u64) / 4) as u32
            };
        }
        self.encode_ms = encode_ms;
        self.decode_ms = decode_ms;

        self.samples.push_back(FrameSample {
            timestamp_ms: now_ms,
            payload_bytes,
            changed: !unchanged,
        });
        let window_start = now_ms.saturating_sub(2_000);
        while let Some(front) = self.samples.front() {
            if front.timestamp_ms < window_start || self.samples.len() > 120 {
                self.samples.pop_front();
            } else {
                break;
            }
        }
        self.recompute_window_metrics();
    }

    fn recompute_window_metrics(&mut self) {
        if self.samples.is_empty() {
            self.measured_fps = 0;
            self.bitrate_kbps = 0;
            return;
        }
        let first_ts = self.samples.front().map_or(0, |s| s.timestamp_ms);
        let last_ts = self.samples.back().map_or(0, |s| s.timestamp_ms);
        let span_ms = last_ts.saturating_sub(first_ts).max(250);
        let total_bytes: usize = self.samples.iter().map(|s| s.payload_bytes).sum();
        let delivered_count = self.samples.len() as u64;
        let changed_count = self.samples.iter().filter(|s| s.changed).count() as u64;
        // Count delivered ticks (including hash-verified unchanged frames when stream is live,
        // capped cleanly by actual tick rate) so HUD reflects genuine capture loop throughput.
        let effective_frames = if changed_count > 0 {
            delivered_count
        } else {
            delivered_count.min(1)
        };
        self.measured_fps = ((effective_frames * 1_000) / span_ms).min(240) as u32;
        self.bitrate_kbps = (((total_bytes as u64) * 8) / span_ms) as u32;
    }

    /// Computes the next adaptive frame delay in milliseconds based on target FPS,
    /// measured RTT + decode overhead, and idle unchanged-frame streak.
    pub fn recommended_next_interval_ms(&self, target_fps: u32, paused: bool) -> u64 {
        if paused {
            return 0;
        }
        let clamped_fps = target_fps.clamp(5, 120) as u64;
        let target_ms = (1_000 / clamped_fps).max(8);
        let overhead_floor = ((self.rtt_ms as u64) / 2)
            .saturating_add(self.decode_ms as u64)
            .min(500);
        let active_interval = target_ms.max(overhead_floor);
        if self.unchanged_streak >= 8 {
            active_interval.max(240)
        } else if self.unchanged_streak >= 3 {
            active_interval.max(120)
        } else {
            active_interval
        }
    }

    /// Formats the compact collapsed floating HUD telemetry pill.
    pub fn format_hud_pill(&self, is_zh: bool, state: &StreamConnectionState) -> String {
        match state {
            StreamConnectionState::Connecting => {
                if is_zh {
                    "连接中...".to_string()
                } else {
                    "Connecting...".to_string()
                }
            }
            StreamConnectionState::Reconnecting { attempt, .. } => {
                if is_zh {
                    format!("重连中 (#{attempt})")
                } else {
                    format!("Reconnecting (#{attempt})")
                }
            }
            StreamConnectionState::Disconnected { .. } => {
                if is_zh {
                    "已断开".to_string()
                } else {
                    "Disconnected".to_string()
                }
            }
            StreamConnectionState::Connected => {
                let rtt = if self.rtt_ms > 0 {
                    format!("{}ms", self.rtt_ms)
                } else {
                    "--ms".to_string()
                };
                let fps = if self.measured_fps > 0 {
                    format!("{}fps", self.measured_fps)
                } else {
                    "0fps".to_string()
                };
                format!("{} {} · {} · {}", self.relay_mode, rtt, fps, self.codec)
            }
        }
    }
}

/// Maps `StreamQuality` to capture JPEG quality (1..=100) and optional max bounding dimensions.
pub fn capture_params_for_quality(quality: StreamQuality) -> (u8, Option<u32>, Option<u32>) {
    match quality {
        StreamQuality::Smooth => (58, Some(1280), Some(720)),
        StreamQuality::Auto => (72, Some(1920), Some(1080)),
        StreamQuality::Hd => (82, Some(1920), Some(1080)),
        StreamQuality::Ultra4K => (88, Some(3840), Some(2160)),
        StreamQuality::Original => (92, None, None),
    }
}

/// Formats codec enum cleanly for HUD display.
pub fn format_codec_label(codec: StreamCodec) -> &'static str {
    match codec {
        StreamCodec::Auto => "Auto",
        StreamCodec::H264 => "H.264",
        StreamCodec::H265 => "HEVC",
        StreamCodec::Vp8 => "VP8",
        StreamCodec::JpegFallback => "JPEG",
    }
}

/// Formats OS badge accurately for remote devices (never mislabeling remote Macs as "Local").
pub fn format_os_badge(os_name: &str, kind: ComputerNodeKind, is_zh: bool) -> String {
    if kind == ComputerNodeKind::CloudServer || kind == ComputerNodeKind::CloudSandbox {
        return if is_zh {
            "云电脑".to_string()
        } else {
            "Cloud".to_string()
        };
    }
    let lower = os_name.to_ascii_lowercase();
    if lower.contains("mac") || lower.contains("darwin") || lower.contains("osx") {
        "macOS".to_string()
    } else if lower.contains("win") {
        "Windows".to_string()
    } else if lower.contains("linux")
        || lower.contains("ubuntu")
        || lower.contains("debian")
        || lower.contains("fedora")
        || lower.contains("arch")
    {
        "Linux".to_string()
    } else if !os_name.trim().is_empty() {
        os_name.split_whitespace().next().unwrap_or("Host").to_string()
    } else {
        "Host".to_string()
    }
}

/// Human-readable byte size formatter (e.g. `12.4 MB`, `512 KB`, `480 B`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Localized status label for a file transfer task (never raw Rust `{:?}` formatting).
pub fn format_transfer_status(status: FileTransferStatus, is_zh: bool) -> &'static str {
    match status {
        FileTransferStatus::Queued => {
            if is_zh { "排队中" } else { "Queued" }
        }
        FileTransferStatus::Running => {
            if is_zh { "传输中" } else { "Transferring" }
        }
        FileTransferStatus::Paused => {
            if is_zh { "已暂停" } else { "Paused" }
        }
        FileTransferStatus::Completed => {
            if is_zh { "已完成" } else { "Completed" }
        }
        FileTransferStatus::Failed => {
            if is_zh { "失败" } else { "Failed" }
        }
        FileTransferStatus::Cancelled => {
            if is_zh { "已取消" } else { "Cancelled" }
        }
    }
}

/// Formats a file transfer progress line (`"12.4 MB / 48.0 MB · 4.2 MB/s"`).
pub fn format_transfer_progress(
    transferred: u64,
    total: u64,
    speed_bps: u64,
    status: FileTransferStatus,
    is_zh: bool,
) -> String {
    let base = format!("{} / {}", format_bytes(transferred), format_bytes(total));
    if status == FileTransferStatus::Running && speed_bps > 0 {
        format!("{base} · {}/s", format_bytes(speed_bps))
    } else {
        format!("{base} · {}", format_transfer_status(status, is_zh))
    }
}

/// Formats a `PowerActionKind` cleanly for user-facing banners & confirmation dialogs.
pub fn format_power_action_label(
    kind: &gpui_telegram_proto::remote_control_contracts::PowerActionKind,
    is_zh: bool,
) -> &'static str {
    use gpui_telegram_proto::remote_control_contracts::PowerActionKind;
    match kind {
        PowerActionKind::Lock => {
            if is_zh { "锁屏" } else { "Lock Screen" }
        }
        PowerActionKind::Sleep => {
            if is_zh { "休眠" } else { "Sleep" }
        }
        PowerActionKind::Reboot => {
            if is_zh { "重启" } else { "Reboot" }
        }
        PowerActionKind::Shutdown | PowerActionKind::ScheduleShutdown { .. } => {
            if is_zh { "关机" } else { "Shutdown" }
        }
        PowerActionKind::WakeOnLan { .. } => {
            if is_zh { "网络唤醒 (WOL)" } else { "Wake-on-LAN" }
        }
    }
}
