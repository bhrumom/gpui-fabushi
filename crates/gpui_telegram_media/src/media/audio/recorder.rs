use super::media_audio_capture::{CaptureUpdate, CAPTURE_FREQUENCY};
use super::wav::{compute_pcm_rms_level, encode_wav_i16, waveform_from_pcm_i16};
use gpui_telegram_core::error::Result;
#[cfg(target_os = "macos")]
use gpui_telegram_core::error::TelegramError;
#[cfg(target_os = "macos")]
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Active OS or software capture backend selected by [`VoiceRecorder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureBackendKind {
    MacOsCoreAudio,
    LinuxPipeWire,
    LinuxPulseAudio,
    LinuxAlsa,
    WindowsNative,
    SoftwareHeadless,
}

/// Callback invoked for every newly captured PCM chunk `(samples_i16, sample_rate_hz)`.
pub type LivePcmCallback = Arc<dyn Fn(&[i16], u32) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedVoiceNote {
    pub wav_bytes: Vec<u8>,
    pub pcm_samples: Vec<i16>,
    pub sample_rate: u32,
    pub duration_ms: i64,
    pub waveform_bars: Vec<u8>,
    pub waveform_5bit: Vec<u8>,
    pub backend_kind: CaptureBackendKind,
    pub peak_amplitude: u16,
}

impl RecordedVoiceNote {
    /// Returns `true` when the recording has no audio samples or is 100% digital silence
    /// (peak amplitude <= 16 out of 32767, e.g. macOS TCC-silenced or disconnected microphone).
    pub fn is_effectively_silent(&self) -> bool {
        self.pcm_samples.is_empty() || self.peak_amplitude <= 16
    }
}

struct RecorderShared {
    samples: Mutex<Vec<i16>>,
    live_drain_cursor: AtomicUsize,
    level: AtomicU16,
    flushing: AtomicBool,
    stopped: AtomicBool,
    sample_rate: u32,
    live_callback: Mutex<Option<LivePcmCallback>>,
}

impl RecorderShared {
    fn push_pcm_chunk(&self, chunk: &[i16]) {
        if chunk.is_empty() {
            return;
        }
        self.level
            .store(compute_pcm_rms_level(chunk), Ordering::Release);
        if let Ok(mut guard) = self.samples.lock() {
            guard.extend_from_slice(chunk);
        }
        let cb = self.live_callback.lock().ok().and_then(|g| g.clone());
        if let Some(callback) = cb {
            callback(chunk, self.sample_rate);
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) mod macos_aq_ffi {
    use std::ffi::c_void;

    pub type AudioQueueRef = *mut c_void;
    pub type AudioQueueBufferRef = *mut AudioQueueBuffer;

    #[repr(C)]
    pub struct AudioStreamBasicDescription {
        pub m_sample_rate: f64,
        pub m_format_id: u32,
        pub m_format_flags: u32,
        pub m_bytes_per_packet: u32,
        pub m_frames_per_packet: u32,
        pub m_bytes_per_frame: u32,
        pub m_channels_per_frame: u32,
        pub m_bits_per_channel: u32,
        pub m_reserved: u32,
    }

    #[repr(C)]
    pub struct AudioQueueBuffer {
        pub m_audio_data_bytes_capacity: u32,
        pub m_audio_data: *mut c_void,
        pub m_audio_data_byte_size: u32,
        pub m_user_data: *mut c_void,
        pub m_packet_description_capacity: u32,
        pub m_packet_descriptions: *mut c_void,
        pub m_packet_description_count: u32,
    }

    pub type InputCb = unsafe extern "C" fn(
        *mut c_void,
        AudioQueueRef,
        AudioQueueBufferRef,
        *const c_void,
        u32,
        *const c_void,
    );

    #[link(name = "AudioToolbox", kind = "framework")]
    unsafe extern "C" {
        pub fn AudioQueueNewInput(
            in_format: *const AudioStreamBasicDescription,
            in_callback_proc: InputCb,
            in_user_data: *mut c_void,
            in_callback_run_loop: *mut c_void,
            in_callback_run_loop_mode: *const c_void,
            in_flags: u32,
            out_aq: *mut AudioQueueRef,
        ) -> i32;
        pub fn AudioQueueAllocateBuffer(
            aq: AudioQueueRef,
            bytes: u32,
            out_buf: *mut AudioQueueBufferRef,
        ) -> i32;
        pub fn AudioQueueEnqueueBuffer(
            aq: AudioQueueRef,
            buf: AudioQueueBufferRef,
            n: u32,
            d: *const c_void,
        ) -> i32;
        pub fn AudioQueueStart(aq: AudioQueueRef, start_time: *const c_void) -> i32;
        pub fn AudioQueuePause(aq: AudioQueueRef) -> i32;
        pub fn AudioQueueStop(aq: AudioQueueRef, immediate: u8) -> i32;
        pub fn AudioQueueDispose(aq: AudioQueueRef, immediate: u8) -> i32;
    }
}

#[cfg(target_os = "macos")]
mod macos_aq {
    use super::macos_aq_ffi::*;
    use super::*;
    use std::ptr;

    pub struct ActiveQueue {
        queue: AudioQueueRef,
        raw_shared: *const RecorderShared,
    }
    unsafe impl Send for ActiveQueue {}

    unsafe extern "C" fn input_callback(
        user_data: *mut c_void, aq: AudioQueueRef, buf: AudioQueueBufferRef,
        _start_time: *const c_void, _num_pkts: u32, _pkt_descs: *const c_void,
    ) {
        if user_data.is_null() || buf.is_null() { return; }
        let shared = unsafe { &*(user_data as *const RecorderShared) };
        if shared.stopped.load(Ordering::Acquire) { return; }
        let b = unsafe { &*buf };
        let byte_len = b.m_audio_data_byte_size as usize;
        if !b.m_audio_data.is_null() && byte_len >= 2 {
            let bytes = unsafe { std::slice::from_raw_parts(b.m_audio_data as *const u8, byte_len) };
            let mut chunk = Vec::with_capacity(bytes.len() / 2);
            for pair in bytes.chunks_exact(2) {
                chunk.push(i16::from_le_bytes([pair[0], pair[1]]));
            }
            shared.push_pcm_chunk(&chunk);
        }
        if !shared.flushing.load(Ordering::Acquire) && !shared.stopped.load(Ordering::Acquire) {
            let _ = unsafe { AudioQueueEnqueueBuffer(aq, buf, 0, ptr::null()) };
        }
    }

    pub fn start_queue(sample_rate: u32, shared: &Arc<RecorderShared>) -> Result<ActiveQueue> {
        let format = AudioStreamBasicDescription {
            m_sample_rate: sample_rate as f64,
            m_format_id: u32::from_be_bytes(*b"lpcm"),
            m_format_flags: 12, // kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked
            m_bytes_per_packet: 2,
            m_frames_per_packet: 1,
            m_bytes_per_frame: 2,
            m_channels_per_frame: 1,
            m_bits_per_channel: 16,
            m_reserved: 0,
        };
        let raw_shared = Arc::into_raw(Arc::clone(shared));
        let mut queue: AudioQueueRef = ptr::null_mut();
        let status = unsafe {
            AudioQueueNewInput(&format, input_callback, raw_shared as *mut c_void, ptr::null_mut(), ptr::null(), 0, &mut queue)
        };
        if status != 0 || queue.is_null() {
            unsafe { drop(Arc::from_raw(raw_shared)); }
            return Err(TelegramError::PermissionDenied(format!(
                "CoreAudio AudioQueueNewInput failed (OSStatus={status})"
            )));
        }
        // ~40ms buffers (1280 bytes at 16kHz mono i16, always 2-byte frame-aligned) for responsive VU metering and low stop latency.
        let buf_bytes = ((((sample_rate as usize) * 2) / 25).clamp(640, 4096) & !1) as u32;
        for _ in 0..4 {
            let mut buf: AudioQueueBufferRef = ptr::null_mut();
            let s1 = unsafe { AudioQueueAllocateBuffer(queue, buf_bytes, &mut buf) };
            let s2 = if s1 == 0 { unsafe { AudioQueueEnqueueBuffer(queue, buf, 0, ptr::null()) } } else { s1 };
            if s2 != 0 {
                shared.stopped.store(true, Ordering::Release);
                unsafe { AudioQueueDispose(queue, 1); drop(Arc::from_raw(raw_shared)); }
                return Err(TelegramError::Internal(format!("AudioQueue buffer setup failed (OSStatus={s2})")));
            }
        }
        let s_start = unsafe { AudioQueueStart(queue, ptr::null()) };
        if s_start != 0 {
            shared.stopped.store(true, Ordering::Release);
            unsafe { AudioQueueDispose(queue, 1); drop(Arc::from_raw(raw_shared)); }
            return Err(TelegramError::PermissionDenied(format!(
                "CoreAudio AudioQueueStart failed (OSStatus={s_start})"
            )));
        }
        Ok(ActiveQueue { queue, raw_shared })
    }

    pub fn stop_queue(aq: ActiveQueue, shared: &RecorderShared) {
        // Set flushing first so in-progress AudioQueue buffers are delivered to input_callback
        // without re-enqueueing, preserving the tail of the user's speech on stop.
        shared.flushing.store(true, Ordering::Release);
        unsafe {
            AudioQueueStop(aq.queue, 0);
        }
        std::thread::sleep(std::time::Duration::from_millis(60));
        shared.stopped.store(true, Ordering::Release);
        unsafe {
            AudioQueueDispose(aq.queue, 1);
            drop(Arc::from_raw(aq.raw_shared));
        }
    }
}

#[cfg(target_os = "linux")]
mod linux_capture {
    use super::*;
    use std::io::Read;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::thread::JoinHandle;

    pub struct LinuxCaptureProcess {
        child: Child,
        reader: Option<JoinHandle<()>>,
    }

    fn find_in_path(bin: &str) -> Option<PathBuf> {
        let path_var = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(bin);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    fn session_available(kind: CaptureBackendKind) -> bool {
        match kind {
            CaptureBackendKind::LinuxPipeWire => std::env::var_os("XDG_RUNTIME_DIR")
                .map(|dir| PathBuf::from(dir).join("pipewire-0").exists())
                .unwrap_or(false),
            CaptureBackendKind::LinuxPulseAudio => {
                if std::env::var_os("PULSE_SERVER").is_some() {
                    return true;
                }
                std::env::var_os("XDG_RUNTIME_DIR")
                    .map(|dir| PathBuf::from(dir).join("pulse").join("native").exists())
                    .unwrap_or(false)
            }
            CaptureBackendKind::LinuxAlsa => std::fs::read_dir("/dev/snd")
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| {
                    e.file_name()
                        .to_str()
                        .is_some_and(|n| n.starts_with("pcmC") && n.ends_with('c'))
                }),
            _ => false,
        }
    }

    pub fn start_capture(
        sample_rate: u32,
        shared: &Arc<RecorderShared>,
    ) -> Option<(CaptureBackendKind, LinuxCaptureProcess)> {
        let sr = sample_rate.to_string();
        let candidates: [(CaptureBackendKind, &str, Vec<String>); 3] = [
            (
                CaptureBackendKind::LinuxPipeWire,
                "pw-record",
                vec![
                    "--format=s16".to_string(),
                    format!("--rate={sr}"),
                    "--channels=1".to_string(),
                    "-".to_string(),
                ],
            ),
            (
                CaptureBackendKind::LinuxPulseAudio,
                "parec",
                vec![
                    "--format=s16le".to_string(),
                    format!("--rate={sr}"),
                    "--channels=1".to_string(),
                    "--raw".to_string(),
                ],
            ),
            (
                CaptureBackendKind::LinuxAlsa,
                "arecord",
                vec![
                    "-q".to_string(),
                    "-f".to_string(),
                    "S16_LE".to_string(),
                    "-r".to_string(),
                    sr,
                    "-c".to_string(),
                    "1".to_string(),
                    "-t".to_string(),
                    "raw".to_string(),
                    "-".to_string(),
                ],
            ),
        ];

        for (kind, bin, args) in candidates {
            if !session_available(kind) {
                continue;
            }
            let Some(exe) = find_in_path(bin) else {
                continue;
            };
            let Ok(mut child) = Command::new(exe)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            else {
                continue;
            };
            if let Ok(Some(_)) = child.try_wait() {
                continue;
            }
            let Some(mut stdout) = child.stdout.take() else {
                let _ = child.kill();
                let _ = child.wait();
                continue;
            };
            let shared_bg = Arc::clone(shared);
            let reader = std::thread::spawn(move || {
                // 20ms frame at 48kHz = 960 mono i16 samples = 1920 bytes
                let mut buf = [0u8; 1920];
                let mut carry: Option<u8> = None;
                while !shared_bg.stopped.load(Ordering::Acquire) {
                    match stdout.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let mut samples = Vec::with_capacity((n + 1) / 2);
                            let mut idx = 0usize;
                            if let Some(prev) = carry.take() {
                                samples.push(i16::from_le_bytes([prev, buf[0]]));
                                idx = 1;
                            }
                            while idx + 1 < n {
                                samples.push(i16::from_le_bytes([buf[idx], buf[idx + 1]]));
                                idx += 2;
                            }
                            if idx < n {
                                carry = Some(buf[idx]);
                            }
                            shared_bg.push_pcm_chunk(&samples);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            });
            return Some((
                kind,
                LinuxCaptureProcess {
                    child,
                    reader: Some(reader),
                },
            ));
        }
        None
    }

    pub fn stop_capture(mut proc_handle: LinuxCaptureProcess, shared: &RecorderShared) {
        shared.stopped.store(true, Ordering::Release);
        let _ = proc_handle.child.kill();
        let _ = proc_handle.child.wait();
        if let Some(reader) = proc_handle.reader.take() {
            let _ = reader.join();
        }
    }

    pub fn query_host_devices() -> (Vec<String>, Vec<String>) {
        let mut inputs = Vec::new();
        let mut outputs = Vec::new();
        if let Some(pactl) = find_in_path("pactl") {
            if let Ok(out) = Command::new(&pactl)
                .args(["list", "short", "sources"])
                .output()
            {
                if out.status.success() {
                    for line in String::from_utf8_lossy(&out.stdout).lines() {
                        if let Some(name) = line.split_whitespace().nth(1) {
                            if !name.ends_with(".monitor") && !inputs.contains(&name.to_string()) {
                                inputs.push(name.to_string());
                            }
                        }
                    }
                }
            }
            if let Ok(out) = Command::new(&pactl)
                .args(["list", "short", "sinks"])
                .output()
            {
                if out.status.success() {
                    for line in String::from_utf8_lossy(&out.stdout).lines() {
                        if let Some(name) = line.split_whitespace().nth(1) {
                            if !outputs.contains(&name.to_string()) {
                                outputs.push(name.to_string());
                            }
                        }
                    }
                }
            }
        }
        if inputs.is_empty() {
            if let Some(arecord) = find_in_path("arecord") {
                if let Ok(out) = Command::new(arecord).arg("-l").output() {
                    if out.status.success() {
                        for line in String::from_utf8_lossy(&out.stdout).lines() {
                            if let Some(rest) = line.strip_prefix("card ") {
                                let label = rest.trim().to_string();
                                if !label.is_empty() && !inputs.contains(&label) {
                                    inputs.push(label);
                                }
                            }
                        }
                    }
                }
            }
        }
        if outputs.is_empty() {
            if let Some(aplay) = find_in_path("aplay") {
                if let Ok(out) = Command::new(aplay).arg("-l").output() {
                    if out.status.success() {
                        for line in String::from_utf8_lossy(&out.stdout).lines() {
                            if let Some(rest) = line.strip_prefix("card ") {
                                let label = rest.trim().to_string();
                                if !label.is_empty() && !outputs.contains(&label) {
                                    outputs.push(label);
                                }
                            }
                        }
                    }
                }
            }
        }
        (inputs, outputs)
    }
}

/// Cross-platform microphone recorder supporting macOS CoreAudio, Linux PipeWire/PulseAudio/ALSA,
/// and deterministic `SoftwareHeadless` capture on headless environments.
pub struct VoiceRecorder {
    sample_rate: u32,
    shared: Arc<RecorderShared>,
    recording: bool,
    backend_kind: CaptureBackendKind,
    started_at: Option<Instant>,
    #[cfg(target_os = "macos")]
    active: Option<macos_aq::ActiveQueue>,
    #[cfg(target_os = "linux")]
    linux_active: Option<linux_capture::LinuxCaptureProcess>,
}

impl Default for VoiceRecorder {
    fn default() -> Self {
        Self::new(CAPTURE_FREQUENCY as u32)
    }
}

impl VoiceRecorder {
    pub fn new(sample_rate: u32) -> Self {
        let clamped_sr = sample_rate.max(8000);
        Self {
            sample_rate: clamped_sr,
            shared: Arc::new(RecorderShared {
                samples: Mutex::new(Vec::new()),
                live_drain_cursor: AtomicUsize::new(0),
                level: AtomicU16::new(0),
                flushing: AtomicBool::new(false),
                stopped: AtomicBool::new(false),
                sample_rate: clamped_sr,
                live_callback: Mutex::new(None),
            }),
            recording: false,
            backend_kind: CaptureBackendKind::SoftwareHeadless,
            started_at: None,
            #[cfg(target_os = "macos")]
            active: None,
            #[cfg(target_os = "linux")]
            linux_active: None,
        }
    }

    pub fn active_backend(&self) -> CaptureBackendKind {
        self.backend_kind
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.started_at
            .map(|s| s.elapsed().as_millis() as u64)
            .unwrap_or(0)
    }

    pub fn captured_samples_count(&self) -> usize {
        self.shared.samples.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn set_live_callback(&mut self, cb: Option<LivePcmCallback>) {
        if let Ok(mut guard) = self.shared.live_callback.lock() {
            *guard = cb;
        }
    }

    /// Drains newly captured PCM samples since the previous drain call without removing
    /// samples from the full recording buffer used by [`VoiceRecorder::stop`].
    pub fn drain_live_pcm_i16(&self) -> Vec<i16> {
        let Ok(guard) = self.shared.samples.lock() else {
            return Vec::new();
        };
        let cursor = self.shared.live_drain_cursor.load(Ordering::Acquire);
        if cursor >= guard.len() {
            return Vec::new();
        }
        let chunk = guard[cursor..].to_vec();
        self.shared
            .live_drain_cursor
            .store(guard.len(), Ordering::Release);
        chunk
    }

    fn stop_os_capture(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(aq) = self.active.take() {
            macos_aq::stop_queue(aq, &self.shared);
        }
        #[cfg(target_os = "linux")]
        if let Some(lp) = self.linux_active.take() {
            linux_capture::stop_capture(lp, &self.shared);
        }
    }

    pub fn start(&mut self) -> Result<()> {
        self.start_capturing(true)
    }

    /// Starts audio capture. When `allow_headless_fallback` is `false`, returns an explicit error
    /// instead of silently falling back to silent `SoftwareHeadless` capture if the OS microphone
    /// backend fails to open.
    pub fn start_capturing(&mut self, allow_headless_fallback: bool) -> Result<()> {
        self.stop_os_capture();
        if let Ok(mut guard) = self.shared.samples.lock() {
            guard.clear();
        }
        self.shared.live_drain_cursor.store(0, Ordering::Release);
        self.shared.level.store(0, Ordering::Release);
        self.shared.flushing.store(false, Ordering::Release);
        self.shared.stopped.store(false, Ordering::Release);

        #[cfg(target_os = "macos")]
        {
            match macos_aq::start_queue(self.sample_rate, &self.shared) {
                Ok(aq) => {
                    self.active = Some(aq);
                    self.backend_kind = CaptureBackendKind::MacOsCoreAudio;
                }
                Err(err) => {
                    if !allow_headless_fallback {
                        return Err(err);
                    }
                    self.backend_kind = CaptureBackendKind::SoftwareHeadless;
                }
            }
            self.recording = true;
            self.started_at = Some(Instant::now());
            return Ok(());
        }

        #[cfg(target_os = "linux")]
        {
            if let Some((kind, handle)) = linux_capture::start_capture(self.sample_rate, &self.shared)
            {
                self.linux_active = Some(handle);
                self.backend_kind = kind;
            } else if !allow_headless_fallback {
                return Err(gpui_telegram_core::error::TelegramError::PermissionDenied(
                    "No active PipeWire, PulseAudio, or ALSA microphone capture backend found"
                        .to_string(),
                ));
            } else {
                self.backend_kind = CaptureBackendKind::SoftwareHeadless;
            }
            self.recording = true;
            self.started_at = Some(Instant::now());
            return Ok(());
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            if !allow_headless_fallback {
                return Err(gpui_telegram_core::error::TelegramError::PermissionDenied(
                    "Native microphone capture backend is unavailable on this platform".to_string(),
                ));
            }
            self.backend_kind = CaptureBackendKind::SoftwareHeadless;
            self.recording = true;
            self.started_at = Some(Instant::now());
            Ok(())
        }
    }

    pub fn feed_external_pcm_i16(&mut self, samples: &[i16]) {
        self.recording = true;
        if self.started_at.is_none() {
            self.started_at = Some(Instant::now());
        }
        self.shared.push_pcm_chunk(samples);
    }

    pub fn is_recording(&self) -> bool {
        self.recording
    }

    pub fn current_level(&self) -> u16 {
        self.shared.level.load(Ordering::Acquire)
    }

    pub fn poll_update(&self) -> CaptureUpdate {
        let len = self
            .shared
            .samples
            .lock()
            .map(|g| g.len() as i32)
            .unwrap_or(0);
        CaptureUpdate {
            samples: len,
            level: self.current_level(),
            finished: !self.recording,
        }
    }

    pub fn stop(&mut self) -> Result<RecordedVoiceNote> {
        self.stop_os_capture();
        self.recording = false;
        let elapsed_ms = self
            .started_at
            .take()
            .map(|s| s.elapsed().as_millis() as u64)
            .unwrap_or(0);
        let mut pcm_samples = self
            .shared
            .samples
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        if pcm_samples.is_empty() && self.backend_kind == CaptureBackendKind::SoftwareHeadless {
            let min_samples = (self.sample_rate as u64 / 50).max(160);
            let max_samples = (self.sample_rate as u64).saturating_mul(2);
            let target_samples = ((elapsed_ms.saturating_mul(self.sample_rate as u64)) / 1000)
                .clamp(min_samples, max_samples) as usize;
            pcm_samples.resize(target_samples, 0);
        }
        let peak_amplitude = pcm_samples
            .iter()
            .map(|&s| s.unsigned_abs())
            .max()
            .unwrap_or(0);
        let duration_ms = ((pcm_samples.len() as i128 * 1000) / self.sample_rate as i128) as i64;
        let wav_bytes = encode_wav_i16(&pcm_samples, self.sample_rate, 1)?;
        let (waveform_bars, waveform_5bit) = waveform_from_pcm_i16(&pcm_samples);
        Ok(RecordedVoiceNote {
            wav_bytes,
            pcm_samples,
            sample_rate: self.sample_rate,
            duration_ms,
            waveform_bars,
            waveform_5bit,
            backend_kind: self.backend_kind,
            peak_amplitude,
        })
    }
}

impl Drop for VoiceRecorder {
    fn drop(&mut self) {
        self.stop_os_capture();
    }
}

#[cfg(target_os = "macos")]
mod macos_devices {
    use std::ffi::c_void;

    #[repr(C)]
    struct AudioObjectPropertyAddress {
        m_selector: u32,
        m_scope: u32,
        m_element: u32,
    }

    #[repr(C)]
    struct CFRange {
        location: isize,
        length: isize,
    }

    type CFStringRef = *const c_void;

    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioObjectGetPropertyDataSize(
            in_object_id: u32,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            out_data_size: *mut u32,
        ) -> i32;
        fn AudioObjectGetPropertyData(
            in_object_id: u32,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            io_data_size: *mut u32,
            out_data: *mut c_void,
        ) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringGetLength(the_string: CFStringRef) -> isize;
        fn CFStringGetCharacters(the_string: CFStringRef, range: CFRange, buffer: *mut u16);
        fn CFRelease(cf: *const c_void);
    }

    fn device_stream_bytes(dev_id: u32, scope: u32) -> u32 {
        let addr = AudioObjectPropertyAddress {
            m_selector: u32::from_be_bytes(*b"stm#"),
            m_scope: scope,
            m_element: 0,
        };
        let mut size = 0u32;
        let st = unsafe {
            AudioObjectGetPropertyDataSize(dev_id, &addr, 0, std::ptr::null(), &mut size)
        };
        if st == 0 { size } else { 0 }
    }

    fn device_name(dev_id: u32) -> Option<String> {
        let addr = AudioObjectPropertyAddress {
            m_selector: u32::from_be_bytes(*b"lnam"),
            m_scope: u32::from_be_bytes(*b"glob"),
            m_element: 0,
        };
        let mut cf_str: CFStringRef = std::ptr::null();
        let mut size = std::mem::size_of::<CFStringRef>() as u32;
        let st = unsafe {
            AudioObjectGetPropertyData(
                dev_id,
                &addr,
                0,
                std::ptr::null(),
                &mut size,
                (&mut cf_str as *mut CFStringRef).cast::<c_void>(),
            )
        };
        if st != 0 || cf_str.is_null() {
            return None;
        }
        let len = unsafe { CFStringGetLength(cf_str) };
        let name = if len > 0 && len < 512 {
            let mut utf16 = vec![0u16; len as usize];
            unsafe {
                CFStringGetCharacters(
                    cf_str,
                    CFRange { location: 0, length: len },
                    utf16.as_mut_ptr(),
                );
            }
            String::from_utf16_lossy(&utf16).trim().to_string()
        } else {
            String::new()
        };
        unsafe { CFRelease(cf_str) };
        if name.is_empty() { None } else { Some(name) }
    }

    pub fn query_host_devices() -> (Vec<String>, Vec<String>) {
        let sys_obj = 1u32;
        let addr = AudioObjectPropertyAddress {
            m_selector: u32::from_be_bytes(*b"dev#"),
            m_scope: u32::from_be_bytes(*b"glob"),
            m_element: 0,
        };
        let mut byte_size = 0u32;
        let st = unsafe {
            AudioObjectGetPropertyDataSize(sys_obj, &addr, 0, std::ptr::null(), &mut byte_size)
        };
        if st != 0 || byte_size < 4 {
            return (Vec::new(), Vec::new());
        }
        let count = (byte_size as usize) / std::mem::size_of::<u32>();
        let mut ids = vec![0u32; count];
        let st2 = unsafe {
            AudioObjectGetPropertyData(
                sys_obj,
                &addr,
                0,
                std::ptr::null(),
                &mut byte_size,
                ids.as_mut_ptr().cast::<c_void>(),
            )
        };
        if st2 != 0 {
            return (Vec::new(), Vec::new());
        }
        let in_scope = u32::from_be_bytes(*b"inpt");
        let out_scope = u32::from_be_bytes(*b"outp");
        let mut inputs = Vec::new();
        let mut outputs = Vec::new();
        for id in ids {
            if id == 0 {
                continue;
            }
            let has_in = device_stream_bytes(id, in_scope) > 0;
            let has_out = device_stream_bytes(id, out_scope) > 0;
            if !has_in && !has_out {
                continue;
            }
            if let Some(name) = device_name(id) {
                if has_in && !inputs.contains(&name) {
                    inputs.push(name.clone());
                }
                if has_out && !outputs.contains(&name) {
                    outputs.push(name);
                }
            }
        }
        (inputs, outputs)
    }
}

#[cfg(target_os = "windows")]
mod windows_devices {
    use std::process::Command;

    pub fn query_host_devices() -> (Vec<String>, Vec<String>) {
        let mut devices = Vec::new();
        if let Ok(out) = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Get-CimInstance Win32_SoundDevice | Select-Object -ExpandProperty Name",
            ])
            .output()
        {
            if out.status.success() {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() && !devices.contains(&trimmed.to_string()) {
                        devices.push(trimmed.to_string());
                    }
                }
            }
        }
        (devices.clone(), devices)
    }
}

/// Enumerates real host audio input (microphone) and output (speaker/headphone) devices,
/// with graceful fallback defaults when running in headless CI without audio hardware.
pub fn enumerate_audio_devices() -> (Vec<String>, Vec<String>) {
    #[cfg(target_os = "macos")]
    let (mut inputs, mut outputs) = macos_devices::query_host_devices();
    #[cfg(target_os = "linux")]
    let (mut inputs, mut outputs) = linux_capture::query_host_devices();
    #[cfg(target_os = "windows")]
    let (mut inputs, mut outputs) = windows_devices::query_host_devices();
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let (mut inputs, mut outputs): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());

    if inputs.is_empty() {
        inputs.push("System Default Microphone".to_string());
    }
    if outputs.is_empty() {
        outputs.push("System Default Output".to_string());
    }
    (inputs, outputs)
}
