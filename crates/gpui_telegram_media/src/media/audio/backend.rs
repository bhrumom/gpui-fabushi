use super::media_audio::PlayerState;
use super::synth::slice_wav_from_offset_ms;
use super::wav::{decode_wav_pcm, encode_wav_i16};
use gpui_telegram_core::error::{Result, TelegramError};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Instant;

/// Active OS or software playback backend selected by [`AudioPlaybackEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioBackendKind {
    MacOsAfplay,
    LinuxPipeWire,
    LinuxPulseAudio,
    LinuxAlsa,
    WindowsPowerShell,
    SoftwareHeadless,
}

/// Pure-Rust WAV speed & volume pre-processor for backends that do not expose native
/// rate/gain flags (`aplay`, `paplay`, `pw-play`, Windows `SoundPlayer`).
pub fn transform_wav_speed_volume(wav_bytes: &[u8], speed: f64, volume: f32) -> Result<Vec<u8>> {
    let decoded = decode_wav_pcm(wav_bytes)?;
    let clamped_speed = speed.clamp(0.5, 2.5);
    let clamped_volume = volume.clamp(0.0, 1.0);
    let channels = usize::from(decoded.channels.max(1));
    let total_in_frames = decoded.samples.len() / channels;

    if total_in_frames == 0 {
        return encode_wav_i16(&[], decoded.sample_rate, decoded.channels);
    }

    let out_frames = if (clamped_speed - 1.0).abs() <= f64::EPSILON {
        total_in_frames
    } else {
        ((total_in_frames as f64) / clamped_speed)
            .round()
            .max(1.0) as usize
    };

    let mut out_samples = Vec::with_capacity(out_frames.saturating_mul(channels));
    for out_idx in 0..out_frames {
        let src_pos = (out_idx as f64) * clamped_speed;
        let idx0 = (src_pos.floor() as usize).min(total_in_frames - 1);
        let idx1 = (idx0 + 1).min(total_in_frames - 1);
        let frac = (src_pos - idx0 as f64).clamp(0.0, 1.0);
        for ch in 0..channels {
            let s0 = decoded.samples[idx0 * channels + ch] as f64;
            let s1 = decoded.samples[idx1 * channels + ch] as f64;
            let interp = s0 + (s1 - s0) * frac;
            let scaled = (interp * f64::from(clamped_volume))
                .round()
                .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
            out_samples.push(scaled);
        }
    }

    encode_wav_i16(&out_samples, decoded.sample_rate, decoded.channels)
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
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

#[cfg(target_os = "linux")]
fn linux_audio_session_available(kind: AudioBackendKind) -> bool {
    match kind {
        AudioBackendKind::LinuxPipeWire => std::env::var_os("XDG_RUNTIME_DIR")
            .map(|dir| PathBuf::from(dir).join("pipewire-0").exists())
            .unwrap_or(false),
        AudioBackendKind::LinuxPulseAudio => {
            if std::env::var_os("PULSE_SERVER").is_some() {
                return true;
            }
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(|dir| PathBuf::from(dir).join("pulse").join("native").exists())
                .unwrap_or(false)
        }
        AudioBackendKind::LinuxAlsa => std::fs::read_dir("/dev/snd")
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("pcmC") && n.ends_with('p'))
            }),
        _ => false,
    }
}

fn make_temp_wav_path(prefix: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "{prefix}_{}_{}.wav",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ))
}

/// Cross-platform OS audio playback controller supporting macOS (`afplay`),
/// Linux (`pw-play`/`paplay`/`aplay`), Windows (`Media.SoundPlayer`), and a deterministic
/// `SoftwareHeadless` fallback when running without audio hardware.
pub struct AudioPlaybackEngine {
    state: PlayerState,
    track_key: Option<String>,
    duration_ms: i64,
    accumulated_ms: i64,
    started_at: Option<Instant>,
    speed: f64,
    volume: f32,
    child: Option<Child>,
    temp_file: Option<PathBuf>,
    backend_kind: AudioBackendKind,
    source_wav: Option<Vec<u8>>,
    software_mode: bool,
}

impl Default for AudioPlaybackEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioPlaybackEngine {
    pub fn new() -> Self {
        Self {
            state: PlayerState::Stopped,
            track_key: None,
            duration_ms: 0,
            accumulated_ms: 0,
            started_at: None,
            speed: 1.0,
            volume: 1.0,
            child: None,
            temp_file: None,
            backend_kind: AudioBackendKind::SoftwareHeadless,
            source_wav: None,
            software_mode: false,
        }
    }

    pub fn active_backend(&self) -> AudioBackendKind {
        self.backend_kind
    }

    pub fn state(&self) -> PlayerState {
        self.state
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn play_wav_bytes(&mut self, track_key: impl Into<String>, wav_bytes: &[u8]) -> Result<()> {
        let decoded = decode_wav_pcm(wav_bytes)?;
        let key = track_key.into();
        self.stop();
        self.source_wav = Some(wav_bytes.to_vec());
        self.track_key = Some(key);
        self.duration_ms = decoded.duration_ms.max(0);
        self.accumulated_ms = 0;
        self.spawn_from_source_wav(0)
    }

    pub fn play_pcm_i16(
        &mut self,
        track_key: impl Into<String>,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
    ) -> Result<()> {
        let wav = encode_wav_i16(samples, sample_rate, channels)?;
        self.play_wav_bytes(track_key, &wav)
    }

    /// Non-blocking PCM chunk playback seam for AI Talk Mode TTS & live WebRTC audio output.
    pub fn play_pcm_chunk_nonblocking(
        &mut self,
        track_key: impl Into<String>,
        samples: &[i16],
        sample_rate: u32,
        channels: u16,
    ) -> Result<()> {
        if samples.is_empty() {
            return Ok(());
        }
        self.play_pcm_i16(track_key, samples, sample_rate, channels)
    }

    pub fn play_file(
        &mut self,
        track_key: impl Into<String>,
        path: &Path,
        duration_ms_hint: Option<i64>,
    ) -> Result<()> {
        if !path.is_file() {
            return Err(TelegramError::NotFound(format!(
                "Audio file not found: {}",
                path.display()
            )));
        }
        let file_bytes = std::fs::read(path).ok();
        let decoded_wav = file_bytes
            .as_deref()
            .and_then(|bytes| decode_wav_pcm(bytes).ok());
        let duration_ms = match duration_ms_hint {
            Some(ms) => ms,
            None => decoded_wav.as_ref().map(|pcm| pcm.duration_ms).unwrap_or(0),
        };
        let key = track_key.into();
        self.stop();
        self.track_key = Some(key.clone());
        self.duration_ms = duration_ms.max(0);
        self.accumulated_ms = 0;
        if decoded_wav.is_some() {
            self.source_wav = file_bytes;
            return self.spawn_from_source_wav(0);
        }
        self.spawn_playback(key, path, self.duration_ms, 0)
    }

    fn spawn_from_source_wav(&mut self, offset_ms: i64) -> Result<()> {
        let key = self
            .track_key
            .clone()
            .unwrap_or_else(|| "audio_track".to_string());
        let raw_wav = match self.source_wav.as_deref() {
            Some(w) => w,
            None => return Ok(()),
        };
        let clamped_offset = if self.duration_ms > 0 {
            offset_ms.clamp(0, self.duration_ms)
        } else {
            offset_ms.max(0)
        };
        let sliced = if clamped_offset > 0 {
            slice_wav_from_offset_ms(raw_wav, clamped_offset as u64)
                .map_err(TelegramError::Internal)?
        } else {
            raw_wav.to_vec()
        };

        #[cfg(not(target_os = "macos"))]
        let prepared = if (self.speed - 1.0).abs() > 0.01 || (self.volume - 1.0).abs() > 0.01 {
            transform_wav_speed_volume(&sliced, self.speed, self.volume)?
        } else {
            sliced
        };
        #[cfg(target_os = "macos")]
        let prepared = sliced;

        let temp_path = make_temp_wav_path("gpui_tg_play");
        std::fs::write(&temp_path, &prepared)?;
        let res = self.spawn_playback(key, &temp_path, self.duration_ms, clamped_offset);
        if res.is_err() || self.software_mode {
            let _ = std::fs::remove_file(&temp_path);
            return res;
        }
        self.temp_file = Some(temp_path);
        Ok(())
    }

    fn stop_playback_process_only(&mut self) {
        if let Some(mut child) = self.child.take() {
            #[cfg(unix)]
            {
                let _ = send_unix_signal(child.id(), libc::SIGCONT);
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(path) = self.temp_file.take() {
            let _ = std::fs::remove_file(path);
        }
        self.started_at = None;
        self.software_mode = false;
    }

    fn activate_software_headless(
        &mut self,
        track_key: String,
        duration_ms: i64,
        start_offset_ms: i64,
    ) {
        self.child = None;
        self.software_mode = true;
        self.backend_kind = AudioBackendKind::SoftwareHeadless;
        self.track_key = Some(track_key);
        self.duration_ms = duration_ms.max(0);
        self.accumulated_ms = start_offset_ms.max(0);
        self.started_at = Some(Instant::now());
        self.state = PlayerState::Playing;
    }

    fn spawn_playback(
        &mut self,
        track_key: String,
        path: &Path,
        duration_ms: i64,
        start_offset_ms: i64,
    ) -> Result<()> {
        self.stop_playback_process_only();

        #[cfg(target_os = "macos")]
        {
            let afplay = Path::new("/usr/bin/afplay");
            if afplay.exists() {
                let vol = self.volume.clamp(0.0, 1.0);
                let spd = self.speed.clamp(0.5, 2.5);
                if let Ok(child) = Command::new(afplay)
                    .args(["-v", &format!("{vol:.3}"), "-r", &format!("{spd:.2}")])
                    .arg(path)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    self.child = Some(child);
                    self.software_mode = false;
                    self.backend_kind = AudioBackendKind::MacOsAfplay;
                    self.track_key = Some(track_key);
                    self.duration_ms = duration_ms.max(0);
                    self.accumulated_ms = start_offset_ms.max(0);
                    self.started_at = Some(Instant::now());
                    self.state = PlayerState::Playing;
                    return Ok(());
                }
            }
            self.activate_software_headless(track_key, duration_ms, start_offset_ms);
            Ok(())
        }

        #[cfg(target_os = "linux")]
        {
            let candidates: [(AudioBackendKind, &str, &[&str]); 3] = [
                (AudioBackendKind::LinuxPipeWire, "pw-play", &[]),
                (AudioBackendKind::LinuxPulseAudio, "paplay", &[]),
                (AudioBackendKind::LinuxAlsa, "aplay", &["-q"]),
            ];
            for (kind, bin, args) in candidates {
                if !linux_audio_session_available(kind) {
                    continue;
                }
                let Some(exe) = find_executable_in_path(bin) else {
                    continue;
                };
                if let Ok(mut child) = Command::new(exe)
                    .args(args)
                    .arg(path)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    if let Ok(Some(exit)) = child.try_wait() {
                        if !exit.success() {
                            continue;
                        }
                    }
                    self.child = Some(child);
                    self.software_mode = false;
                    self.backend_kind = kind;
                    self.track_key = Some(track_key);
                    self.duration_ms = duration_ms.max(0);
                    self.accumulated_ms = start_offset_ms.max(0);
                    self.started_at = Some(Instant::now());
                    self.state = PlayerState::Playing;
                    return Ok(());
                }
            }
            self.activate_software_headless(track_key, duration_ms, start_offset_ms);
            Ok(())
        }

        #[cfg(target_os = "windows")]
        {
            if let Some(ps) = find_executable_in_path("powershell.exe")
                .or_else(|| find_executable_in_path("powershell"))
            {
                let escaped = path.to_string_lossy().replace('\'', "''");
                let script = format!("(New-Object Media.SoundPlayer '{escaped}').PlaySync()");
                if let Ok(mut child) = Command::new(ps)
                    .args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-WindowStyle",
                        "Hidden",
                        "-Command",
                        &script,
                    ])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    if let Ok(Some(exit)) = child.try_wait() {
                        if !exit.success() {
                            self.activate_software_headless(
                                track_key,
                                duration_ms,
                                start_offset_ms,
                            );
                            return Ok(());
                        }
                    }
                    self.child = Some(child);
                    self.software_mode = false;
                    self.backend_kind = AudioBackendKind::WindowsPowerShell;
                    self.track_key = Some(track_key);
                    self.duration_ms = duration_ms.max(0);
                    self.accumulated_ms = start_offset_ms.max(0);
                    self.started_at = Some(Instant::now());
                    self.state = PlayerState::Playing;
                    return Ok(());
                }
            }
            self.activate_software_headless(track_key, duration_ms, start_offset_ms);
            Ok(())
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = path;
            self.activate_software_headless(track_key, duration_ms, start_offset_ms);
            Ok(())
        }
    }

    pub fn seek_ms(&mut self, target_ms: i64) -> Result<()> {
        let clamped = if self.duration_ms > 0 {
            target_ms.clamp(0, self.duration_ms)
        } else {
            target_ms.max(0)
        };
        let was_playing = self.state == PlayerState::Playing;
        if was_playing {
            if self.source_wav.is_some() {
                if self.duration_ms > 0 && clamped >= self.duration_ms {
                    self.stop_playback_process_only();
                    self.accumulated_ms = self.duration_ms;
                    self.state = PlayerState::StoppedAtEnd;
                    return Ok(());
                }
                return self.spawn_from_source_wav(clamped);
            }
            if self.software_mode {
                self.accumulated_ms = clamped;
                self.started_at = Some(Instant::now());
            }
            return Ok(());
        }
        self.stop_playback_process_only();
        self.accumulated_ms = clamped;
        self.started_at = None;
        if self.state == PlayerState::StoppedAtEnd
            && self.duration_ms > 0
            && clamped < self.duration_ms
        {
            self.state = PlayerState::Paused;
        }
        Ok(())
    }

    pub fn set_speed_live(&mut self, speed: f64) -> Result<()> {
        let clamped = speed.clamp(0.5, 2.5);
        if self.state == PlayerState::Playing {
            let pos = self.position_ms();
            self.speed = clamped;
            if self.source_wav.is_some() {
                return self.seek_ms(pos);
            }
            if self.software_mode {
                self.accumulated_ms = pos;
                self.started_at = Some(Instant::now());
            }
        } else {
            self.speed = clamped;
        }
        Ok(())
    }

    pub fn pause(&mut self) -> Result<()> {
        self.poll_state();
        if self.state != PlayerState::Playing {
            return Ok(());
        }
        if let Some(started) = self.started_at.take() {
            let delta = ((started.elapsed().as_millis() as f64) * self.speed).round() as i64;
            self.accumulated_ms = self.accumulated_ms.saturating_add(delta);
            if self.duration_ms > 0 {
                self.accumulated_ms = self.accumulated_ms.min(self.duration_ms);
            }
        }
        #[cfg(unix)]
        if let Some(child) = &self.child {
            let _ = send_unix_signal(child.id(), libc::SIGSTOP);
        }
        #[cfg(target_os = "windows")]
        {
            self.stop_playback_process_only();
        }
        self.state = PlayerState::Paused;
        Ok(())
    }

    pub fn resume(&mut self) -> Result<()> {
        if self.state != PlayerState::Paused {
            return Ok(());
        }
        #[cfg(unix)]
        if let Some(child) = &self.child {
            if !send_unix_signal(child.id(), libc::SIGCONT) {
                return Err(TelegramError::Internal(
                    "Failed to resume audio playback".into(),
                ));
            }
            self.started_at = Some(Instant::now());
            self.state = PlayerState::Playing;
            return Ok(());
        }
        if !self.software_mode && self.source_wav.is_some() {
            let offset = self.accumulated_ms;
            return self.spawn_from_source_wav(offset);
        }
        self.started_at = Some(Instant::now());
        self.state = PlayerState::Playing;
        Ok(())
    }

    pub fn stop(&mut self) {
        self.stop_playback_process_only();
        self.source_wav = None;
        self.accumulated_ms = 0;
        self.duration_ms = 0;
        self.track_key = None;
        self.state = PlayerState::Stopped;
    }

    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed.clamp(0.5, 2.5);
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
    }

    pub fn poll_state(&mut self) -> PlayerState {
        if let Some(child) = &mut self.child {
            if let Ok(Some(exit)) = child.try_wait() {
                if let Some(started) = self.started_at.take() {
                    let delta =
                        ((started.elapsed().as_millis() as f64) * self.speed).round() as i64;
                    self.accumulated_ms = self.accumulated_ms.saturating_add(delta);
                }
                self.child = None;
                if let Some(path) = self.temp_file.take() {
                    let _ = std::fs::remove_file(path);
                }
                self.state = if exit.success() {
                    if self.duration_ms > 0 {
                        self.accumulated_ms = self.duration_ms;
                    }
                    PlayerState::StoppedAtEnd
                } else {
                    PlayerState::StoppedAtError
                };
            }
        } else if self.software_mode && self.state == PlayerState::Playing {
            if let Some(started) = self.started_at {
                let live = ((started.elapsed().as_millis() as f64) * self.speed).round() as i64;
                if self.duration_ms > 0 && self.accumulated_ms.saturating_add(live) >= self.duration_ms
                {
                    self.started_at = None;
                    self.accumulated_ms = self.duration_ms;
                    self.state = PlayerState::StoppedAtEnd;
                }
            }
        }
        self.state
    }

    pub fn position_ms(&mut self) -> i64 {
        self.poll_state();
        let live = self
            .started_at
            .map(|s| ((s.elapsed().as_millis() as f64) * self.speed).round() as i64)
            .unwrap_or(0);
        let pos = self.accumulated_ms.saturating_add(live);
        if self.duration_ms > 0 {
            pos.min(self.duration_ms)
        } else {
            pos
        }
    }

    pub fn duration_ms(&self) -> i64 {
        self.duration_ms
    }

    pub fn current_track_key(&self) -> Option<&str> {
        self.track_key.as_deref()
    }
}

impl Drop for AudioPlaybackEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(unix)]
fn send_unix_signal(pid: u32, sig: libc::c_int) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: `libc::kill` is an async-signal-safe POSIX syscall for valid positive PIDs.
    unsafe { libc::kill(pid as libc::pid_t, sig) == 0 }
}
