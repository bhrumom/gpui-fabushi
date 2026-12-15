//! Human-priority input arbiter, double-Escape kill switch, pointer movement tolerance,
//! LIFO held-input tracker with partial-send recovery, and cross-platform process identity
//! verification (PID + start-time anti-reuse protection).
//!
//! Absorbs deterministic human-takeover semantics into Fabushi's single native OS engine:
//! - Every Fabushi-synthesized OS event carries [`FABUSHI_EVENT_TAG`] (`0x05C7_D1FE`) in
//!   `kCGEventSourceUserData` / `dwExtraInfo` / XTest device metadata so passive monitors
//!   ignore self-injected input.
//! - Double-Escape within [`DOUBLE_ESC_WINDOW_MS`] (`1000ms`) triggers [`KillSwitchOutcome::KillAll`]
//!   in EVERY mode; a single Escape triggers [`KillSwitchOutcome::ClearOverlayAndSpeech`].
//! - [`HumanInputArbiter`] auto-yields on human key/click/scroll/drag/qualified-pointer-move
//!   in `Drive` and `DryRun` modes, never interrupts the user in `Background` or `Guide` modes,
//!   and enforces a [`USER_IDLE_COOLDOWN_MS`] (`1500ms`) idle window after human input.

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Tag stamped onto every OS event synthesized by Fabushi (`kCGEventSourceUserData` on macOS,
/// `dwExtraInfo` on Windows, XTest slave tagging on Linux) so passive human-input monitors
/// cleanly ignore Fabushi's own actions.
pub const FABUSHI_EVENT_TAG: i64 = 0x05C7_D1FE;

/// Time window in milliseconds within which two Escape presses trigger [`KillSwitchOutcome::KillAll`].
pub const DOUBLE_ESC_WINDOW_MS: u64 = 1_000;

/// Cooldown window in milliseconds after human input before an autonomous CUA loop may resume.
pub const USER_IDLE_COOLDOWN_MS: u64 = 1_500;

/// Minimum straight-line travel (in logical points) required in [`PointerTolerance::Assistive`] mode.
pub const ASSISTIVE_MIN_TRAVEL_PT: f64 = 48.0;

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Active interaction mode governing whether passive human input interrupts the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ArbiterMode {
    #[default]
    DryRun,
    Background,
    Drive,
    Guide,
}

impl ArbiterMode {
    /// Returns `true` when passive human input (key/click/scroll/drag/qualified pointer move)
    /// should immediately yield control away from the agent.
    ///
    /// In `Background` and `Guide` modes the user continues working freely on their desktop,
    /// so ordinary pointer/keyboard activity does NOT interrupt the agent (double-Escape kill
    /// switch remains active in EVERY mode).
    pub const fn interrupts_on_human_input(self) -> bool {
        matches!(self, Self::Drive | Self::DryRun)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DryRun => "dry_run",
            Self::Background => "background",
            Self::Drive => "drive",
            Self::Guide => "guide",
        }
    }
}

/// Outcome produced by [`KillSwitch::on_escape_at`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KillSwitchOutcome {
    /// No escape event processed.
    None,
    /// First Escape press: immediately clear draw overlays and stop speech playback.
    ClearOverlayAndSpeech,
    /// Second Escape within [`DOUBLE_ESC_WINDOW_MS`]: hard emergency stop in every mode.
    KillAll,
}

/// Double-Escape kill switch active across all interaction modes.
#[derive(Debug, Clone, Default)]
pub struct KillSwitch {
    last_escape_ms: Option<u64>,
    window_ms: u64,
}

impl KillSwitch {
    pub const fn new() -> Self {
        Self {
            last_escape_ms: None,
            window_ms: DOUBLE_ESC_WINDOW_MS,
        }
    }

    pub const fn with_window_ms(window_ms: u64) -> Self {
        Self {
            last_escape_ms: None,
            window_ms: if window_ms == 0 {
                DOUBLE_ESC_WINDOW_MS
            } else {
                window_ms
            },
        }
    }

    /// Processes an Escape press at timestamp `now_ms`.
    pub fn on_escape_at(&mut self, now_ms: u64) -> KillSwitchOutcome {
        if let Some(prev) = self.last_escape_ms {
            if now_ms >= prev && now_ms.saturating_sub(prev) <= self.window_ms {
                self.last_escape_ms = None;
                return KillSwitchOutcome::KillAll;
            }
        }
        self.last_escape_ms = Some(now_ms);
        KillSwitchOutcome::ClearOverlayAndSpeech
    }

    /// Processes an Escape press using current wall-clock milliseconds.
    pub fn on_escape(&mut self) -> KillSwitchOutcome {
        self.on_escape_at(now_epoch_ms())
    }

    pub fn reset(&mut self) {
        self.last_escape_ms = None;
    }
}

/// Motion filtering preset preventing accidental desk-bump / head-tracker jitters from
/// interrupting active agent work while keeping deliberate pointer movement instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PointerTolerance {
    /// 2 pointer move samples within 250ms.
    Sensitive,
    /// 3 pointer move samples within 250ms.
    #[default]
    Standard,
    /// 3 pointer move samples within 500ms AND >= 48pt straight-line displacement.
    Assistive,
}

impl PointerTolerance {
    pub const fn min_moves(self) -> usize {
        match self {
            Self::Sensitive => 2,
            Self::Standard => 3,
            Self::Assistive => 3,
        }
    }

    pub const fn window_ms(self) -> u64 {
        match self {
            Self::Sensitive => 250,
            Self::Standard => 250,
            Self::Assistive => 500,
        }
    }

    pub const fn min_travel_pt(self) -> f64 {
        match self {
            Self::Sensitive | Self::Standard => 0.0,
            Self::Assistive => ASSISTIVE_MIN_TRAVEL_PT,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sensitive => "sensitive",
            Self::Standard => "standard",
            Self::Assistive => "assistive",
        }
    }
}

/// Passive OS input event observed by the host input tap / hook.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HumanInputEvent {
    Escape,
    Key,
    Click,
    Scroll,
    Drag,
    PointerMove { x: f64, y: f64 },
    /// Synthetic fail-safe interrupt (e.g. Windows hook pump lost or portal GlobalShortcut).
    ExternalInterrupt { reason: String },
}

/// Arbitration decision emitted by [`HumanInputArbiter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum ArbiterDecision {
    /// Event carried [`FABUSHI_EVENT_TAG`] and originated from Fabushi itself.
    IgnoredSelfEvent,
    /// Event did not trigger interruption (agent idle, Background/Guide mode, or below pointer tolerance).
    PassThrough,
    /// Single Escape press: dismiss overlays & stop speech immediately without killing the session.
    ClearOverlayAndSpeech,
    /// Deliberate human input detected in `Drive`/`DryRun`: yield control and enforce idle cooldown.
    YieldToHuman { reason: String, idle_until_ms: u64 },
    /// Double-Escape kill switch or fatal hook-loss failsafe: hard stop all active sessions.
    KillAll { reason: String },
}

#[derive(Debug, Clone, Copy)]
struct PointerMoveSample {
    ts_ms: u64,
    x: f64,
    y: f64,
}

#[derive(Debug)]
struct ArbiterInner {
    mode: ArbiterMode,
    tolerance: PointerTolerance,
    agent_busy: bool,
    kill_switch: KillSwitch,
    pointer_samples: VecDeque<PointerMoveSample>,
    last_human_input_ms: Option<u64>,
    idle_cooldown_ms: u64,
    yield_count: u64,
    kill_count: u64,
}

/// Snapshot of [`HumanInputArbiter`] state for diagnostics & UI status indicators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanInputArbiterSnapshot {
    pub mode: ArbiterMode,
    pub tolerance: PointerTolerance,
    pub agent_busy: bool,
    pub last_human_input_ms: Option<u64>,
    pub idle_cooldown_ms: u64,
    pub yield_count: u64,
    pub kill_count: u64,
}

/// Thread-safe human-priority input arbiter coordinating Escape kill-switch,
/// pointer movement tolerance, and post-takeover user-idle cooldown.
#[derive(Debug)]
pub struct HumanInputArbiter {
    inner: Mutex<ArbiterInner>,
}

impl Default for HumanInputArbiter {
    fn default() -> Self {
        Self::new(ArbiterMode::Background, PointerTolerance::Standard)
    }
}

impl HumanInputArbiter {
    pub fn new(mode: ArbiterMode, tolerance: PointerTolerance) -> Self {
        Self {
            inner: Mutex::new(ArbiterInner {
                mode,
                tolerance,
                agent_busy: false,
                kill_switch: KillSwitch::new(),
                pointer_samples: VecDeque::with_capacity(8),
                last_human_input_ms: None,
                idle_cooldown_ms: USER_IDLE_COOLDOWN_MS,
                yield_count: 0,
                kill_count: 0,
            }),
        }
    }

    pub fn set_mode(&self, mode: ArbiterMode) {
        let mut guard = self.inner.lock();
        guard.mode = mode;
        guard.pointer_samples.clear();
    }

    pub fn mode(&self) -> ArbiterMode {
        self.inner.lock().mode
    }

    pub fn set_pointer_tolerance(&self, tolerance: PointerTolerance) {
        let mut guard = self.inner.lock();
        guard.tolerance = tolerance;
        guard.pointer_samples.clear();
    }

    pub fn pointer_tolerance(&self) -> PointerTolerance {
        self.inner.lock().tolerance
    }

    pub fn set_agent_busy(&self, busy: bool) {
        let mut guard = self.inner.lock();
        guard.agent_busy = busy;
        if !busy {
            guard.pointer_samples.clear();
        }
    }

    pub fn is_agent_busy(&self) -> bool {
        self.inner.lock().agent_busy
    }

    pub fn snapshot(&self) -> HumanInputArbiterSnapshot {
        let g = self.inner.lock();
        HumanInputArbiterSnapshot {
            mode: g.mode,
            tolerance: g.tolerance,
            agent_busy: g.agent_busy,
            last_human_input_ms: g.last_human_input_ms,
            idle_cooldown_ms: g.idle_cooldown_ms,
            yield_count: g.yield_count,
            kill_count: g.kill_count,
        }
    }

    /// Returns `true` when at least [`USER_IDLE_COOLDOWN_MS`] (`1.5s`) have elapsed since the
    /// last human input that interrupted the agent (or when no human interruption has occurred).
    pub fn is_user_idle_at(&self, now_ms: u64) -> bool {
        let g = self.inner.lock();
        match g.last_human_input_ms {
            None => true,
            Some(last) => now_ms.saturating_sub(last) >= g.idle_cooldown_ms,
        }
    }

    /// Returns remaining milliseconds before the user-idle cooldown expires (`0` when ready).
    pub fn remaining_idle_cooldown_ms(&self, now_ms: u64) -> u64 {
        let g = self.inner.lock();
        match g.last_human_input_ms {
            None => 0,
            Some(last) => {
                let elapsed = now_ms.saturating_sub(last);
                g.idle_cooldown_ms.saturating_sub(elapsed)
            }
        }
    }

    pub fn is_user_idle(&self) -> bool {
        self.is_user_idle_at(now_epoch_ms())
    }

    pub fn clear_human_cooldown(&self) {
        let mut g = self.inner.lock();
        g.last_human_input_ms = None;
        g.pointer_samples.clear();
    }

    /// Evaluates a passive OS input event at `now_ms`.
    ///
    /// Events carrying `event_tag == Some(FABUSHI_EVENT_TAG)` are always ignored.
    pub fn evaluate_event_at(
        &self,
        event: HumanInputEvent,
        event_tag: Option<i64>,
        now_ms: u64,
    ) -> ArbiterDecision {
        if event_tag == Some(FABUSHI_EVENT_TAG) {
            return ArbiterDecision::IgnoredSelfEvent;
        }

        let mut g = self.inner.lock();

        match event {
            HumanInputEvent::Escape => match g.kill_switch.on_escape_at(now_ms) {
                KillSwitchOutcome::KillAll => {
                    g.last_human_input_ms = Some(now_ms);
                    g.pointer_samples.clear();
                    g.kill_count = g.kill_count.saturating_add(1);
                    ArbiterDecision::KillAll {
                        reason: "double_escape_kill_switch".to_string(),
                    }
                }
                KillSwitchOutcome::ClearOverlayAndSpeech => {
                    ArbiterDecision::ClearOverlayAndSpeech
                }
                KillSwitchOutcome::None => ArbiterDecision::PassThrough,
            },
            HumanInputEvent::ExternalInterrupt { reason } => {
                g.last_human_input_ms = Some(now_ms);
                g.pointer_samples.clear();
                g.kill_count = g.kill_count.saturating_add(1);
                ArbiterDecision::KillAll { reason }
            }
            HumanInputEvent::Key
            | HumanInputEvent::Click
            | HumanInputEvent::Scroll
            | HumanInputEvent::Drag => {
                let reason = match event {
                    HumanInputEvent::Key => "human_key_input",
                    HumanInputEvent::Click => "human_mouse_click",
                    HumanInputEvent::Scroll => "human_scroll_input",
                    HumanInputEvent::Drag => "human_mouse_drag",
                    _ => "human_input",
                };
                if !g.mode.interrupts_on_human_input() || !g.agent_busy {
                    return ArbiterDecision::PassThrough;
                }
                g.last_human_input_ms = Some(now_ms);
                g.pointer_samples.clear();
                g.yield_count = g.yield_count.saturating_add(1);
                ArbiterDecision::YieldToHuman {
                    reason: reason.to_string(),
                    idle_until_ms: now_ms.saturating_add(g.idle_cooldown_ms),
                }
            }
            HumanInputEvent::PointerMove { x, y } => {
                if !g.mode.interrupts_on_human_input() || !g.agent_busy {
                    return ArbiterDecision::PassThrough;
                }
                let win_ms = g.tolerance.window_ms();
                let min_moves = g.tolerance.min_moves();
                let min_travel = g.tolerance.min_travel_pt();

                while let Some(front) = g.pointer_samples.front() {
                    if now_ms.saturating_sub(front.ts_ms) > win_ms {
                        g.pointer_samples.pop_front();
                    } else {
                        break;
                    }
                }
                g.pointer_samples.push_back(PointerMoveSample { ts_ms: now_ms, x, y });

                if g.pointer_samples.len() < min_moves {
                    return ArbiterDecision::PassThrough;
                }
                if min_travel > 0.0 {
                    let Some(oldest) = g.pointer_samples.front() else {
                        return ArbiterDecision::PassThrough;
                    };
                    let dx = x - oldest.x;
                    let dy = y - oldest.y;
                    let dist = (dx * dx + dy * dy).sqrt();
                    if dist < min_travel {
                        return ArbiterDecision::PassThrough;
                    }
                }
                g.last_human_input_ms = Some(now_ms);
                g.pointer_samples.clear();
                g.yield_count = g.yield_count.saturating_add(1);
                ArbiterDecision::YieldToHuman {
                    reason: format!("human_pointer_move({})", g.tolerance.as_str()),
                    idle_until_ms: now_ms.saturating_add(g.idle_cooldown_ms),
                }
            }
        }
    }

    pub fn evaluate_event(&self, event: HumanInputEvent, event_tag: Option<i64>) -> ArbiterDecision {
        self.evaluate_event_at(event, event_tag, now_epoch_ms())
    }
}

/// Held OS input item tracked for deterministic LIFO release on interrupt, error, or drop.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HeldInputItem {
    Key { code: String },
    MouseButton { button: String },
}

/// Single step in a batch OS input sequence (used by [`HeldInputTracker::partial_send_recovery_ups`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldInputStep {
    pub item: HeldInputItem,
    pub is_down: bool,
}

type DropReleaseCallback = Arc<dyn Fn(Vec<HeldInputItem>) + Send + Sync>;

/// LIFO stack tracking currently depressed keys and mouse buttons so emergency takeover,
/// UIPI partial-send interruptions, or task drop NEVER leave stuck modifiers or held clicks.
pub struct HeldInputTracker {
    stack: Mutex<Vec<HeldInputItem>>,
    on_drop_release: Mutex<Option<DropReleaseCallback>>,
}

impl std::fmt::Debug for HeldInputTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeldInputTracker")
            .field("held_count", &self.stack.lock().len())
            .finish()
    }
}

impl Default for HeldInputTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl HeldInputTracker {
    pub fn new() -> Self {
        Self {
            stack: Mutex::new(Vec::new()),
            on_drop_release: Mutex::new(None),
        }
    }

    pub fn with_drop_release<F>(release_fn: F) -> Self
    where
        F: Fn(Vec<HeldInputItem>) + Send + Sync + 'static,
    {
        Self {
            stack: Mutex::new(Vec::new()),
            on_drop_release: Mutex::new(Some(Arc::new(release_fn))),
        }
    }

    pub fn set_drop_release<F>(&self, release_fn: F)
    where
        F: Fn(Vec<HeldInputItem>) + Send + Sync + 'static,
    {
        *self.on_drop_release.lock() = Some(Arc::new(release_fn));
    }

    /// Records a key-down or mouse-button-down (deduplicated so duplicate downs move to top of LIFO).
    pub fn push_down(&self, item: HeldInputItem) {
        let mut stack = self.stack.lock();
        if let Some(pos) = stack.iter().position(|existing| existing == &item) {
            stack.remove(pos);
        }
        stack.push(item);
    }

    /// Marks a previously held key or button as released.
    pub fn mark_up(&self, item: &HeldInputItem) -> bool {
        let mut stack = self.stack.lock();
        if let Some(pos) = stack.iter().rposition(|existing| existing == item) {
            stack.remove(pos);
            true
        } else {
            false
        }
    }

    /// Drains all held items in strict **LIFO** release order (last pressed -> first released).
    pub fn drain_release_lifo(&self) -> Vec<HeldInputItem> {
        let mut stack = self.stack.lock();
        let mut out = Vec::with_capacity(stack.len());
        while let Some(item) = stack.pop() {
            out.push(item);
        }
        out
    }

    pub fn snapshot(&self) -> Vec<HeldInputItem> {
        self.stack.lock().clone()
    }

    pub fn len(&self) -> usize {
        self.stack.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.stack.lock().is_empty()
    }

    /// Computes exact LIFO release-up items for dangling downs left behind when an OS batch
    /// injection API (e.g. Windows `SendInput` under UIPI / secure desktop) only delivered
    /// `sent_count` events out of `sent_sequence`.
    pub fn partial_send_recovery_ups(
        sent_sequence: &[HeldInputStep],
        sent_count: usize,
    ) -> Vec<HeldInputItem> {
        let delivered = sent_count.min(sent_sequence.len());
        let mut dangling: Vec<HeldInputItem> = Vec::new();
        for step in &sent_sequence[..delivered] {
            if step.is_down {
                if let Some(pos) = dangling.iter().position(|x| x == &step.item) {
                    dangling.remove(pos);
                }
                dangling.push(step.item.clone());
            } else if let Some(pos) = dangling.iter().rposition(|x| x == &step.item) {
                dangling.remove(pos);
            }
        }
        dangling.reverse();
        dangling
    }
}

impl Drop for HeldInputTracker {
    fn drop(&mut self) {
        let remaining = self.drain_release_lifo();
        if !remaining.is_empty() {
            if let Some(cb) = self.on_drop_release.lock().clone() {
                cb(remaining);
            }
        }
    }
}

/// Stable OS process identity `(pid, start_time_us)` preventing PID-reuse privacy leaks across
/// private-mode captures, accessibility walks, and background actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub pid: u32,
    /// Process start timestamp in microseconds (OS-monotonic / epoch ticks normalized to us).
    pub start_time_us: u64,
}

impl ProcessIdentity {
    /// Verifies that the OS process with `self.pid` is STILL alive AND has the exact same
    /// start timestamp as when this identity was bound.
    pub fn is_same_process_alive(&self) -> bool {
        probe_process_identity(self.pid)
            .is_some_and(|live| live.pid == self.pid && live.start_time_us == self.start_time_us)
    }
}

/// Pure-Rust parser for Linux `/proc/<pid>/stat` field 22 (`starttime` in clock ticks),
/// scanning strictly AFTER the **last** `)` so process `comm` names containing spaces or
/// parentheses can never shift field offsets.
pub fn parse_linux_proc_stat_starttime(stat_contents: &str) -> Option<u64> {
    let close_paren = stat_contents.rfind(')')?;
    let after = stat_contents.get(close_paren + 1..)?.trim_start();
    // Fields after `)` begin at field 3 (`state`). Field 22 (`starttime`) is 0-based index 19.
    let field_22 = after.split_whitespace().nth(19)?;
    field_22.parse::<u64>().ok()
}

/// Probes the live OS identity `(pid, start_time_us)` for `pid`, returning `None` if the
/// process does not exist, has already exited (including Windows zombies), or cannot be queried.
pub fn probe_process_identity(pid: u32) -> Option<ProcessIdentity> {
    if pid == 0 {
        return None;
    }

    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn fabushi_proc_start_time(pid: i32, out_sec: *mut u64, out_usec: *mut u64) -> bool;
        }
        let mut sec = 0u64;
        let mut usec = 0u64;
        let ok = unsafe { fabushi_proc_start_time(pid as i32, &mut sec, &mut usec) };
        if !ok {
            return None;
        }
        let start_time_us = sec.saturating_mul(1_000_000).saturating_add(usec);
        Some(ProcessIdentity { pid, start_time_us })
    }

    #[cfg(target_os = "linux")]
    {
        let stat_path = format!("/proc/{pid}/stat");
        let raw = std::fs::read_to_string(stat_path).ok()?;
        let ticks = parse_linux_proc_stat_starttime(&raw)?;
        let ticks_per_sec = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        let hz = if ticks_per_sec > 0 {
            ticks_per_sec as u64
        } else {
            100
        };
        let start_time_us = ticks.saturating_mul(1_000_000) / hz;
        Some(ProcessIdentity { pid, start_time_us })
    }

    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::{CloseHandle, FILETIME};
        use windows::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_ACCESS_RIGHTS,
            PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
        };

        // PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE (0x0010_0000)
        let access = PROCESS_ACCESS_RIGHTS(PROCESS_QUERY_LIMITED_INFORMATION.0 | 0x0010_0000);
        let handle = unsafe { OpenProcess(access, false, pid) }.ok()?;
        // Catch exited zombie processes whose handles remain open: alive iff WAIT_TIMEOUT (0x102).
        const WAIT_TIMEOUT_CODE: u32 = 0x0000_0102;
        let wait_res = unsafe { WaitForSingleObject(handle, 0) };
        if wait_res.0 != WAIT_TIMEOUT_CODE {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return None;
        }
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok = unsafe {
            GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user)
        }
        .is_ok();
        unsafe {
            let _ = CloseHandle(handle);
        }
        if !ok {
            return None;
        }
        // FILETIME is 100-nanosecond intervals since 1601-01-01; convert to microseconds.
        let ft_100ns = (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
        let start_time_us = ft_100ns / 10;
        Some(ProcessIdentity { pid, start_time_us })
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = pid;
        None
    }
}

/// Passive OS human-input tap status returned when starting/querying the native listen-only tap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanInputTapStatus {
    pub supported: bool,
    pub running: bool,
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limitation: Option<String>,
}

/// Callback type notified whenever the native listen-only human-input tap receives a decision.
pub type NativeTapDecisionHandler = Arc<dyn Fn(ArbiterDecision) + Send + Sync>;

#[cfg(target_os = "macos")]
mod macos_tap {
    use super::*;
    use parking_lot::RwLock;

    struct ActiveTapSink {
        arbiter: Arc<HumanInputArbiter>,
        on_decision: NativeTapDecisionHandler,
    }

    static TAP_SINK: RwLock<Option<ActiveTapSink>> = RwLock::new(None);

    unsafe extern "C" {
        fn fabushi_start_human_input_tap(
            cb: extern "C" fn(event_kind: i32, x: f64, y: f64, user_data: i64),
        ) -> bool;
        fn fabushi_stop_human_input_tap();
        fn fabushi_is_human_input_tap_running() -> bool;
    }

    extern "C" fn on_native_human_event(event_kind: i32, x: f64, y: f64, user_data: i64) {
        let ev = match event_kind {
            1 => HumanInputEvent::Escape,
            2 => HumanInputEvent::Key,
            3 => HumanInputEvent::Click,
            4 => HumanInputEvent::Scroll,
            5 => HumanInputEvent::Drag,
            6 => HumanInputEvent::PointerMove { x, y },
            _ => return,
        };
        let sink = TAP_SINK.read();
        let Some(active) = sink.as_ref() else {
            return;
        };
        let tag = (user_data != 0).then_some(user_data);
        let decision = active.arbiter.evaluate_event(ev, tag);
        if !matches!(
            decision,
            ArbiterDecision::IgnoredSelfEvent | ArbiterDecision::PassThrough
        ) {
            (active.on_decision)(decision);
        }
    }

    pub fn start_tap(
        arbiter: Arc<HumanInputArbiter>,
        on_decision: NativeTapDecisionHandler,
    ) -> HumanInputTapStatus {
        if crate::is_headless_test_env() {
            return HumanInputTapStatus {
                supported: true,
                running: false,
                backend: "macos_cgeventtap_listen_only".to_string(),
                limitation: Some("headless test mode active".to_string()),
            };
        }
        *TAP_SINK.write() = Some(ActiveTapSink {
            arbiter,
            on_decision,
        });
        let started = unsafe { fabushi_start_human_input_tap(on_native_human_event) };
        if !started {
            *TAP_SINK.write() = None;
        }
        HumanInputTapStatus {
            supported: true,
            running: started,
            backend: "macos_cgeventtap_listen_only".to_string(),
            limitation: (!started).then(|| {
                "macOS CGEventTap failed to start; grant Accessibility or Input Monitoring permission to Fabushi"
                    .to_string()
            }),
        }
    }

    pub fn stop_tap() {
        if !crate::is_headless_test_env() {
            unsafe { fabushi_stop_human_input_tap() };
        }
        *TAP_SINK.write() = None;
    }

    pub fn tap_status() -> HumanInputTapStatus {
        let running = if crate::is_headless_test_env() {
            false
        } else {
            unsafe { fabushi_is_human_input_tap_running() }
        };
        HumanInputTapStatus {
            supported: true,
            running,
            backend: "macos_cgeventtap_listen_only".to_string(),
            limitation: None,
        }
    }
}

/// Starts the host's passive listen-only human-input monitor (macOS `CGEventTap`), forwarding
/// non-self human input decisions to `on_decision`.
pub fn start_native_human_input_tap(
    arbiter: Arc<HumanInputArbiter>,
    on_decision: NativeTapDecisionHandler,
) -> HumanInputTapStatus {
    #[cfg(target_os = "macos")]
    {
        macos_tap::start_tap(arbiter, on_decision)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (arbiter, on_decision);
        HumanInputTapStatus {
            supported: false,
            running: false,
            backend: format!("{}_passive_monitor", std::env::consts::OS),
            limitation: Some(
                "listen-only CGEventTap is macOS-specific; use platform hook / portal stop monitor"
                    .to_string(),
            ),
        }
    }
}

/// Stops the host's passive listen-only human-input monitor if running.
pub fn stop_native_human_input_tap() {
    #[cfg(target_os = "macos")]
    {
        macos_tap::stop_tap();
    }
}

/// Queries the current status of the host's passive listen-only human-input monitor.
pub fn native_human_input_tap_status() -> HumanInputTapStatus {
    #[cfg(target_os = "macos")]
    {
        macos_tap::tap_status()
    }
    #[cfg(not(target_os = "macos"))]
    {
        HumanInputTapStatus {
            supported: false,
            running: false,
            backend: format!("{}_passive_monitor", std::env::consts::OS),
            limitation: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn kill_switch_single_vs_double_escape_in_every_mode() {
        for mode in [
            ArbiterMode::DryRun,
            ArbiterMode::Background,
            ArbiterMode::Drive,
            ArbiterMode::Guide,
        ] {
            let arbiter = HumanInputArbiter::new(mode, PointerTolerance::Standard);
            assert_eq!(
                arbiter.evaluate_event_at(HumanInputEvent::Escape, None, 1_000),
                ArbiterDecision::ClearOverlayAndSpeech
            );
            assert_eq!(
                arbiter.evaluate_event_at(HumanInputEvent::Escape, None, 1_900),
                ArbiterDecision::KillAll {
                    reason: "double_escape_kill_switch".to_string()
                }
            );
            // Window resets after kill-all; next single Escape after window is ClearOverlayAndSpeech.
            assert_eq!(
                arbiter.evaluate_event_at(HumanInputEvent::Escape, None, 3_500),
                ArbiterDecision::ClearOverlayAndSpeech
            );
        }
    }

    #[test]
    fn self_tagged_events_are_always_ignored() {
        let arbiter = HumanInputArbiter::new(ArbiterMode::Drive, PointerTolerance::Sensitive);
        arbiter.set_agent_busy(true);
        assert_eq!(
            arbiter.evaluate_event_at(HumanInputEvent::Click, Some(FABUSHI_EVENT_TAG), 100),
            ArbiterDecision::IgnoredSelfEvent
        );
        assert_eq!(
            arbiter.evaluate_event_at(HumanInputEvent::Escape, Some(FABUSHI_EVENT_TAG), 150),
            ArbiterDecision::IgnoredSelfEvent
        );
        assert_eq!(arbiter.snapshot().yield_count, 0);
        assert_eq!(arbiter.snapshot().kill_count, 0);
    }

    #[test]
    fn background_and_guide_never_yield_on_ordinary_human_input() {
        for mode in [ArbiterMode::Background, ArbiterMode::Guide] {
            let arbiter = HumanInputArbiter::new(mode, PointerTolerance::Sensitive);
            arbiter.set_agent_busy(true);
            assert_eq!(
                arbiter.evaluate_event_at(HumanInputEvent::Key, None, 100),
                ArbiterDecision::PassThrough
            );
            assert_eq!(
                arbiter.evaluate_event_at(HumanInputEvent::Click, None, 120),
                ArbiterDecision::PassThrough
            );
            assert_eq!(
                arbiter.evaluate_event_at(
                    HumanInputEvent::PointerMove { x: 10.0, y: 10.0 },
                    None,
                    140
                ),
                ArbiterDecision::PassThrough
            );
            assert_eq!(
                arbiter.evaluate_event_at(
                    HumanInputEvent::PointerMove { x: 200.0, y: 200.0 },
                    None,
                    160
                ),
                ArbiterDecision::PassThrough
            );
        }
    }

    #[test]
    fn pointer_tolerance_presets_enforce_counts_windows_and_assistive_travel() {
        // Sensitive: 2 moves within 250ms
        let sensitive = HumanInputArbiter::new(ArbiterMode::Drive, PointerTolerance::Sensitive);
        sensitive.set_agent_busy(true);
        assert_eq!(
            sensitive.evaluate_event_at(
                HumanInputEvent::PointerMove { x: 0.0, y: 0.0 },
                None,
                1_000
            ),
            ArbiterDecision::PassThrough
        );
        assert!(matches!(
            sensitive.evaluate_event_at(
                HumanInputEvent::PointerMove { x: 2.0, y: 0.0 },
                None,
                1_200
            ),
            ArbiterDecision::YieldToHuman { .. }
        ));

        // Standard: 3 moves within 250ms
        let standard = HumanInputArbiter::new(ArbiterMode::Drive, PointerTolerance::Standard);
        standard.set_agent_busy(true);
        assert_eq!(
            standard.evaluate_event_at(
                HumanInputEvent::PointerMove { x: 0.0, y: 0.0 },
                None,
                1_000
            ),
            ArbiterDecision::PassThrough
        );
        assert_eq!(
            standard.evaluate_event_at(
                HumanInputEvent::PointerMove { x: 5.0, y: 0.0 },
                None,
                1_100
            ),
            ArbiterDecision::PassThrough
        );
        // After 250ms expires from move #1, sample #1 drops so move #3 only makes 2 samples.
        assert_eq!(
            standard.evaluate_event_at(
                HumanInputEvent::PointerMove { x: 10.0, y: 0.0 },
                None,
                1_300
            ),
            ArbiterDecision::PassThrough
        );
        // Now 3rd move within 250ms triggers yield.
        assert!(matches!(
            standard.evaluate_event_at(
                HumanInputEvent::PointerMove { x: 15.0, y: 0.0 },
                None,
                1_340
            ),
            ArbiterDecision::YieldToHuman {
                idle_until_ms: 2_840,
                ..
            }
        ));
        assert!(!standard.is_user_idle_at(2_000));
        assert_eq!(standard.remaining_idle_cooldown_ms(2_000), 840);
        assert!(standard.is_user_idle_at(2_840));

        // Assistive: 3 moves within 500ms AND >= 48pt straight-line travel
        let assistive = HumanInputArbiter::new(ArbiterMode::Drive, PointerTolerance::Assistive);
        assistive.set_agent_busy(true);
        assert_eq!(
            assistive.evaluate_event_at(
                HumanInputEvent::PointerMove { x: 100.0, y: 100.0 },
                None,
                1_000
            ),
            ArbiterDecision::PassThrough
        );
        assert_eq!(
            assistive.evaluate_event_at(
                HumanInputEvent::PointerMove { x: 110.0, y: 110.0 },
                None,
                1_150
            ),
            ArbiterDecision::PassThrough
        );
        // 3rd move only 20pt from start (< 48pt): must NOT interrupt assistive user.
        assert_eq!(
            assistive.evaluate_event_at(
                HumanInputEvent::PointerMove { x: 120.0, y: 100.0 },
                None,
                1_300
            ),
            ArbiterDecision::PassThrough
        );
        // 4th move at +60pt straight-line distance within 500ms triggers yield!
        assert!(matches!(
            assistive.evaluate_event_at(
                HumanInputEvent::PointerMove { x: 160.0, y: 100.0 },
                None,
                1_400
            ),
            ArbiterDecision::YieldToHuman { .. }
        ));
    }

    #[test]
    fn held_input_tracker_lifo_drop_and_partial_send_recovery() {
        let released = Arc::new(Mutex::new(Vec::new()));
        let released_clone = Arc::clone(&released);
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = Arc::clone(&calls);

        {
            let tracker = HeldInputTracker::with_drop_release(move |items| {
                calls_clone.fetch_add(1, Ordering::SeqCst);
                *released_clone.lock() = items;
            });
            tracker.push_down(HeldInputItem::Key {
                code: "cmd".to_string(),
            });
            tracker.push_down(HeldInputItem::Key {
                code: "shift".to_string(),
            });
            tracker.push_down(HeldInputItem::MouseButton {
                button: "left".to_string(),
            });
            assert_eq!(tracker.len(), 3);
        }

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            *released.lock(),
            vec![
                HeldInputItem::MouseButton {
                    button: "left".to_string()
                },
                HeldInputItem::Key {
                    code: "shift".to_string()
                },
                HeldInputItem::Key {
                    code: "cmd".to_string()
                },
            ]
        );

        // Partial send recovery: SendInput delivered 3 of 5 steps -> shift & cmd left dangling.
        let seq = vec![
            HeldInputStep {
                item: HeldInputItem::Key {
                    code: "ctrl".into(),
                },
                is_down: true,
            },
            HeldInputStep {
                item: HeldInputItem::Key {
                    code: "shift".into(),
                },
                is_down: true,
            },
            HeldInputStep {
                item: HeldInputItem::Key { code: "c".into() },
                is_down: true,
            },
            HeldInputStep {
                item: HeldInputItem::Key { code: "c".into() },
                is_down: false,
            },
            HeldInputStep {
                item: HeldInputItem::Key {
                    code: "shift".into(),
                },
                is_down: false,
            },
        ];
        let ups = HeldInputTracker::partial_send_recovery_ups(&seq, 3);
        assert_eq!(
            ups,
            vec![
                HeldInputItem::Key { code: "c".into() },
                HeldInputItem::Key {
                    code: "shift".into()
                },
                HeldInputItem::Key {
                    code: "ctrl".into()
                },
            ]
        );
        let ups_after_4 = HeldInputTracker::partial_send_recovery_ups(&seq, 4);
        assert_eq!(
            ups_after_4,
            vec![
                HeldInputItem::Key {
                    code: "shift".into()
                },
                HeldInputItem::Key {
                    code: "ctrl".into()
                },
            ]
        );
    }

    #[test]
    fn parse_linux_proc_stat_handles_spaces_and_parens_in_comm() {
        let sample = "4242 (my (weird) app) S 1 4242 4242 0 -1 4194304 100 0 0 0 10 2 0 0 20 0 4 0 987654 1234567 500";
        assert_eq!(parse_linux_proc_stat_starttime(sample), Some(987654));
        assert_eq!(parse_linux_proc_stat_starttime("broken"), None);
    }

    #[test]
    fn probe_current_process_identity_matches_itself() {
        let pid = std::process::id();
        let ident = probe_process_identity(pid).expect("current process identity must resolve");
        assert_eq!(ident.pid, pid);
        assert!(ident.is_same_process_alive());
        assert!(probe_process_identity(0).is_none());
    }
}
