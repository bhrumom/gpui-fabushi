//! Transformation 4 — Short-Video Hardware Twin -> Live 120Hz Native 3D Atomic Pose Handoff.
//!
//! Keeps rapid swipe flicking on `PlaybackTrack::HardwareVideoTwin` (`AVFoundation` / `VideoToolbox`
//! zero-3D-GPU hardware decode) while `dwell_ms < settle_threshold_ms` (default `55 ms`) and no
//! interactive user input has arrived, then atomically switches on the next VSync to
//! `PlaybackTrack::LiveNative3D { synced_pose, interactive }` with exact `0.0` pose discontinuity.

use serde::{Deserialize, Serialize};

use super::tour_spline::{CameraPose, CameraTourSpline};

/// Default card settle duration (`55 ms`) before transitioning from hardware video twin to live 3D.
pub const DEFAULT_SETTLE_THRESHOLD_MS: u64 = 55;
/// Swipe inter-arrival window (`180 ms`) classifying consecutive swipes as a rapid flick burst.
pub const DEFAULT_RAPID_FLICK_WINDOW_MS: u64 = 180;

/// Active visual playback track driving the scene viewport surface on the current VSync.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum PlaybackTrack {
    /// Hardware video-twin playback (`AVFoundation` / `VideoToolbox` -> `IOSurface`), 0% 3D GPU load.
    HardwareVideoTwin,
    /// Live 120Hz Native 3D stage initialized to the exact pose at the handoff VSync timestamp.
    LiveNative3D {
        synced_pose: CameraPose,
        interactive: bool,
    },
}

impl PlaybackTrack {
    #[inline]
    pub fn is_hardware_video_twin(&self) -> bool {
        matches!(self, Self::HardwareVideoTwin)
    }

    #[inline]
    pub fn is_live_native_3d(&self) -> bool {
        matches!(self, Self::LiveNative3D { .. })
    }
}

/// Interactive user input events that trigger immediate atomic takeover from video twin to live 3D.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UserTakeoverSignal {
    PointerDown,
    Wheel,
    KeyDown,
}

/// Cause of the most recent `HardwareVideoTwin -> LiveNative3D` atomic transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HandoffTriggerReason {
    DwellSettled,
    ImmediateUserInput(UserTakeoverSignal),
}

/// Tunable policy parameters for [`VideoTwinHandoffController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoTwinHandoffConfig {
    pub settle_threshold_ms: u64,
    pub rapid_flick_window_ms: u64,
}

impl Default for VideoTwinHandoffConfig {
    fn default() -> Self {
        Self {
            settle_threshold_ms: DEFAULT_SETTLE_THRESHOLD_MS,
            rapid_flick_window_ms: DEFAULT_RAPID_FLICK_WINDOW_MS,
        }
    }
}

/// Read-only telemetry snapshot of the handoff state machine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoTwinHandoffSnapshot {
    pub track: PlaybackTrack,
    pub dwell_ms: u64,
    pub video_t_secs: f32,
    pub live_tour_t_secs: f32,
    pub last_swipe_interval_ms: Option<u64>,
    pub rapid_flick_streak: u32,
    pub handoff_generation: u64,
    pub last_trigger_reason: Option<HandoffTriggerReason>,
}

/// Deterministic VSync-atomic pose handoff controller bridging hardware video-twin playback
/// and live 120Hz Native 3D rendering.
#[derive(Debug, Clone)]
pub struct VideoTwinHandoffController {
    config: VideoTwinHandoffConfig,
    active_card_slug: String,
    track: PlaybackTrack,
    dwell_ms: u64,
    video_t_secs: f32,
    live_tour_t_secs: f32,
    last_card_switch_clock_ms: Option<u64>,
    last_swipe_interval_ms: Option<u64>,
    rapid_flick_streak: u32,
    pending_input_signal: Option<UserTakeoverSignal>,
    handoff_generation: u64,
    last_trigger_reason: Option<HandoffTriggerReason>,
}

impl Default for VideoTwinHandoffController {
    fn default() -> Self {
        Self::new(VideoTwinHandoffConfig::default())
    }
}

impl VideoTwinHandoffController {
    pub fn new(config: VideoTwinHandoffConfig) -> Self {
        Self {
            config,
            active_card_slug: String::new(),
            track: PlaybackTrack::HardwareVideoTwin,
            dwell_ms: 0,
            video_t_secs: 0.0,
            live_tour_t_secs: 0.0,
            last_card_switch_clock_ms: None,
            last_swipe_interval_ms: None,
            rapid_flick_streak: 0,
            pending_input_signal: None,
            handoff_generation: 0,
            last_trigger_reason: None,
        }
    }

    pub fn config(&self) -> VideoTwinHandoffConfig {
        self.config
    }

    pub fn active_card_slug(&self) -> &str {
        &self.active_card_slug
    }

    #[inline]
    pub fn track(&self) -> PlaybackTrack {
        self.track
    }

    #[inline]
    pub fn dwell_ms(&self) -> u64 {
        self.dwell_ms
    }

    #[inline]
    pub fn video_t_secs(&self) -> f32 {
        self.video_t_secs
    }

    #[inline]
    pub fn live_tour_t_secs(&self) -> f32 {
        self.live_tour_t_secs
    }

    #[inline]
    pub fn rapid_flick_streak(&self) -> u32 {
        self.rapid_flick_streak
    }

    #[inline]
    pub fn is_rapid_flicking(&self) -> bool {
        self.rapid_flick_streak >= 1 && self.dwell_ms < self.config.settle_threshold_ms
    }

    #[inline]
    pub fn handoff_generation(&self) -> u64 {
        self.handoff_generation
    }

    #[inline]
    pub fn last_trigger_reason(&self) -> Option<HandoffTriggerReason> {
        self.last_trigger_reason
    }

    pub fn snapshot(&self) -> VideoTwinHandoffSnapshot {
        VideoTwinHandoffSnapshot {
            track: self.track,
            dwell_ms: self.dwell_ms,
            video_t_secs: self.video_t_secs,
            live_tour_t_secs: self.live_tour_t_secs,
            last_swipe_interval_ms: self.last_swipe_interval_ms,
            rapid_flick_streak: self.rapid_flick_streak,
            handoff_generation: self.handoff_generation,
            last_trigger_reason: self.last_trigger_reason,
        }
    }

    /// Invoked at millisecond 0 when the user swipes onto a new card.
    ///
    /// Resets the stage back to `PlaybackTrack::HardwareVideoTwin` (0% 3D GPU load) and measures
    /// swipe flick cadence relative to the previous card switch.
    pub fn on_card_activated(
        &mut self,
        card_slug: impl Into<String>,
        clock_now_ms: u64,
        initial_video_t_secs: f32,
    ) {
        if let Some(prev_ms) = self.last_card_switch_clock_ms {
            let interval = clock_now_ms.saturating_sub(prev_ms);
            self.last_swipe_interval_ms = Some(interval);
            if interval <= self.config.rapid_flick_window_ms {
                self.rapid_flick_streak = self.rapid_flick_streak.saturating_add(1);
            } else {
                self.rapid_flick_streak = 0;
            }
        }
        self.last_card_switch_clock_ms = Some(clock_now_ms);
        self.active_card_slug = card_slug.into();
        self.track = PlaybackTrack::HardwareVideoTwin;
        self.dwell_ms = 0;
        let clean_t = sanitize_timestamp(initial_video_t_secs);
        self.video_t_secs = clean_t;
        self.live_tour_t_secs = clean_t;
        self.pending_input_signal = None;
        self.last_trigger_reason = None;
    }

    /// Updates the latest decoded hardware video-twin presentation timestamp (`CMTimeGetSeconds`).
    #[inline]
    pub fn set_video_timestamp(&mut self, video_t_secs: f32) {
        self.video_t_secs = sanitize_timestamp(video_t_secs);
    }

    /// Convenience notification helpers for `pointer_down`, `wheel`, and `key_down` takeover signals.
    pub fn notify_pointer_down(&mut self) {
        self.notify_user_input(UserTakeoverSignal::PointerDown);
    }

    pub fn notify_wheel(&mut self) {
        self.notify_user_input(UserTakeoverSignal::Wheel);
    }

    pub fn notify_key_down(&mut self) {
        self.notify_user_input(UserTakeoverSignal::KeyDown);
    }

    /// Queues an interactive takeover signal to commit atomically on the next VSync tick
    /// (or immediately upgrades an active auto-tour `LiveNative3D` stage to `interactive: true`).
    pub fn notify_user_input(&mut self, signal: UserTakeoverSignal) {
        match &mut self.track {
            PlaybackTrack::HardwareVideoTwin => {
                if self.pending_input_signal.is_none() {
                    self.pending_input_signal = Some(signal);
                }
            }
            PlaybackTrack::LiveNative3D { interactive, .. } => {
                *interactive = true;
                self.last_trigger_reason = Some(HandoffTriggerReason::ImmediateUserInput(signal));
            }
        }
    }

    /// Resumes automatic camera tour spline playback (`KeyT`) while staying on `LiveNative3D`.
    pub fn resume_auto_tour(&mut self, spline: &CameraTourSpline) -> PlaybackTrack {
        let synced_pose = spline.sample_tour_pose(self.live_tour_t_secs);
        self.track = PlaybackTrack::LiveNative3D {
            synced_pose,
            interactive: false,
        };
        self.track
    }

    /// Advances the VSync clock by `dt_ms` with the current hardware video timestamp `video_t_secs`
    /// and atomically evaluates whether to remain on `HardwareVideoTwin` or cut over to `LiveNative3D`.
    pub fn on_vsync_tick(
        &mut self,
        dt_ms: u64,
        video_t_secs: f32,
        spline: &CameraTourSpline,
    ) -> PlaybackTrack {
        self.dwell_ms = self.dwell_ms.saturating_add(dt_ms);
        let clean_video_t = sanitize_timestamp(video_t_secs);

        match self.track {
            PlaybackTrack::HardwareVideoTwin => {
                self.video_t_secs = clean_video_t;
                if let Some(sig) = self.pending_input_signal.take() {
                    return self.commit_atomic_handoff(
                        clean_video_t,
                        true,
                        HandoffTriggerReason::ImmediateUserInput(sig),
                        spline,
                    );
                }
                if self.dwell_ms >= self.config.settle_threshold_ms {
                    return self.commit_atomic_handoff(
                        clean_video_t,
                        false,
                        HandoffTriggerReason::DwellSettled,
                        spline,
                    );
                }
                PlaybackTrack::HardwareVideoTwin
            }
            PlaybackTrack::LiveNative3D {
                synced_pose: _,
                interactive,
            } => {
                if !interactive {
                    self.live_tour_t_secs += dt_ms as f32 * 0.001;
                    let synced_pose = spline.sample_tour_pose(self.live_tour_t_secs);
                    self.track = PlaybackTrack::LiveNative3D {
                        synced_pose,
                        interactive: false,
                    };
                }
                self.track
            }
        }
    }

    fn commit_atomic_handoff(
        &mut self,
        handoff_t_secs: f32,
        interactive: bool,
        reason: HandoffTriggerReason,
        spline: &CameraTourSpline,
    ) -> PlaybackTrack {
        let synced_pose = spline.sample_tour_pose(handoff_t_secs);
        self.live_tour_t_secs = handoff_t_secs;
        self.rapid_flick_streak = 0;
        self.handoff_generation = self.handoff_generation.saturating_add(1);
        self.last_trigger_reason = Some(reason);
        self.track = PlaybackTrack::LiveNative3D {
            synced_pose,
            interactive,
        };
        self.track
    }
}

#[inline]
fn sanitize_timestamp(t: f32) -> f32 {
    if t.is_finite() && t >= 0.0 { t } else { 0.0 }
}
