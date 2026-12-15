//! Unified 4-mode Computer-Use interaction state machine, capture privacy scopes,
//! dual-enforceable Guide allowlist, Background OS-global shortcut protection,
//! and per-vendor disclosure consent tracking.
//!
//! Invariants:
//! - Default execution mode is [`CuaInteractionMode::DryRun`] (fail-closed, posts nothing).
//! - [`CuaInteractionMode::Guide`] never synthesizes OS input (read-only + overlay/answer only).
//! - [`CuaInteractionMode::Background`] refuses OS-global shortcuts and aborts the rest of
//!   that turn so follow-up typing meant for a launcher cannot land inside the target app.
//! - [`CuaInteractionMode::Drive`] requires explicit `drive_consent`; revoking consent
//!   immediately stops any active turn and reverts to `DryRun`.
//! - All user-facing strings use canonical **Fabushi** branding.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::policy::{ComputerDeliveryMode, CuaToolActionClass, classify_computer_tool};
use super::router::HostOs;

/// Default cap on mode-scoped session history entries retained for follow-up context.
pub const DEFAULT_MODE_HISTORY_CAP: usize = 6;
/// Default TTL (30 minutes) for mode-scoped acting history entries.
pub const DEFAULT_MODE_HISTORY_TTL_MS: u64 = 30 * 60 * 1_000;

/// Verbs allowed in [`CuaInteractionMode::Guide`] mode (read-only + overlay/annotation/answer).
pub const GUIDE_SAFE_VERBS: &[&str] = &[
    "say", "done", "note", "task", "wait", "inspect", "point_at", "el_point", "draw", "ink",
    "box", "highlight", "circle", "ellipse", "line", "arrow", "stroke", "step", "label", "card",
    "text", "pen", "marker", "erase", "clear", "answer", "el_box", "el_highlight", "el_circle",
    "el_ellipse", "el_arrow", "el_step", "el_label", "el_card", "el_answer",
];

/// Non-acting Fabushi tools permitted in [`CuaInteractionMode::Guide`] in addition to
/// [`CuaToolActionClass::ReadOnly`] tools.
pub const GUIDE_EXTRA_SAFE_TOOLS: &[&str] = &[
    "computer_guide_draw", "computer_overlay_draw", "computer_overlay_clear",
    "computer_answer_card", "computer_point", "computer_say", "computer_note", "computer_wait",
    "computer_inspect", "computer_list", "computer_status",
];

/// Execution mode governing how Fabushi interacts with the host desktop or target app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CuaInteractionMode {
    /// Plans commands and displays previews without synthesizing OS input.
    #[default]
    DryRun,
    /// Acts inside a target app via AX or PID-scoped delivery without moving the user's cursor.
    Background,
    /// Synthesizes real foreground HID mouse/keyboard input; requires explicit `drive_consent`.
    Drive,
    /// Teaching & screen-annotation mode only; never clicks, types, focuses, or launches apps.
    Guide,
}

impl CuaInteractionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DryRun => "dry-run",
            Self::Background => "background",
            Self::Drive => "drive",
            Self::Guide => "guide",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dry-run" | "dry_run" | "dryrun" => Some(Self::DryRun),
            "background" | "bg" => Some(Self::Background),
            "drive" | "foreground" => Some(Self::Drive),
            "guide" | "annotate" => Some(Self::Guide),
            _ => None,
        }
    }

    pub const fn is_read_only(self) -> bool {
        matches!(self, Self::DryRun | Self::Guide)
    }

    pub const fn posts_os_input(self) -> bool {
        matches!(self, Self::Background | Self::Drive)
    }

    pub const fn moves_user_pointer(self) -> bool {
        matches!(self, Self::Drive)
    }

    pub const fn yields_on_human_input(self) -> bool {
        matches!(self, Self::DryRun | Self::Drive)
    }

    pub const fn allows_client_recovery(self) -> bool {
        matches!(self, Self::DryRun | Self::Background)
    }

    pub const fn default_delivery_mode(self) -> Option<ComputerDeliveryMode> {
        match self {
            Self::Background => Some(ComputerDeliveryMode::Background),
            Self::Drive => Some(ComputerDeliveryMode::Foreground),
            Self::DryRun | Self::Guide => None,
        }
    }
}

/// Capture privacy boundary negotiated for a Computer-Use session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum CapturePrivacyScope {
    /// Captures the full active display (excluding Fabushi's own protected windows).
    #[default]
    Screen,
    /// Private mode: bound to one OS process identity (`pid` + `process_start_time_us`).
    AppPrivate {
        pid: u32,
        process_start_time_us: u64,
        app_name: String,
    },
}

impl CapturePrivacyScope {
    pub const fn is_private(&self) -> bool {
        matches!(self, Self::AppPrivate { .. })
    }

    pub fn target_app_name(&self) -> Option<&str> {
        match self {
            Self::Screen => None,
            Self::AppPrivate { app_name, .. } => Some(app_name.as_str()),
        }
    }

    pub fn validate(&self) -> Result<(), ModeTransitionError> {
        if let Self::AppPrivate { pid, process_start_time_us, app_name } = self {
            if *pid == 0 {
                return Err(ModeTransitionError::InvalidPrivateScope {
                    reason: "app_private capture requires a non-zero target PID".into(),
                });
            }
            if *process_start_time_us == 0 {
                return Err(ModeTransitionError::InvalidPrivateScope {
                    reason: "app_private capture requires non-zero process_start_time_us".into(),
                });
            }
            let trimmed = app_name.trim();
            if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
                return Err(ModeTransitionError::InvalidPrivateScope {
                    reason: "app_private capture requires printable app_name (1..=256 chars)".into(),
                });
            }
        }
        Ok(())
    }

    pub fn matches_process(&self, pid: u32, process_start_time_us: u64) -> bool {
        match self {
            Self::Screen => true,
            Self::AppPrivate { pid: p, process_start_time_us: s, .. } => {
                *p == pid && *s == process_start_time_us
            }
        }
    }

    /// Privacy filter for `frontmost_app`: in `AppPrivate`, never leaks another app's name.
    pub fn sanitize_frontmost_app(&self, observed_app: Option<&str>) -> Option<String> {
        let candidate = observed_app?.trim();
        if candidate.is_empty() {
            return None;
        }
        match self {
            Self::Screen => Some(candidate.to_string()),
            Self::AppPrivate { app_name, .. } => candidate
                .eq_ignore_ascii_case(app_name.trim())
                .then(|| app_name.trim().to_string()),
        }
    }
}

/// Errors returned when validating mode switches or capture privacy scope updates.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ModeTransitionError {
    #[error("cannot change interaction mode while an active turn is running; stop the current task first")]
    BusyTurn,
    #[error("interaction mode `{mode}` is not supported by this client")]
    ModeUnavailable { mode: &'static str },
    #[error("Drive mode requires explicit user consent (`drive_consent = true`)")]
    DriveConsentRequired,
    #[error("invalid capture privacy scope: {reason}")]
    InvalidPrivateScope { reason: String },
}

/// Outcome of evaluating a command verb or tool against the active interaction mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum ModeActionDecision {
    Allow,
    Refuse { code: String, reason: String },
    /// Refuses the action AND aborts the remainder of the current model turn.
    RefuseAndAbortTurn { code: String, reason: String },
}

/// Effect reported when `drive_consent` changes on [`CuaModeSessionState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriveConsentChange {
    pub stopped_active_turn: bool,
    pub reverted_to_dry_run: bool,
}

/// One mode-scoped session history entry retained for follow-up disambiguation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeHistoryEntry {
    pub timestamp_ms: u64,
    pub mode: CuaInteractionMode,
    pub request: String,
    pub outcome: String,
    pub from_user: bool,
}

/// Returns `true` when `verb` is permitted in [`CuaInteractionMode::Guide`] mode.
pub fn is_guide_safe_verb(verb: &str) -> bool {
    let norm = verb.trim().to_ascii_lowercase();
    GUIDE_SAFE_VERBS.contains(&norm.as_str())
}

/// Returns `true` when a Fabushi Computer-Use tool is permitted in [`CuaInteractionMode::Guide`].
pub fn is_guide_safe_tool(tool_name: &str) -> bool {
    let class = classify_computer_tool(tool_name);
    if class.is_blocked_browser_shadow() {
        return false;
    }
    if class == CuaToolActionClass::ReadOnly {
        return true;
    }
    let normalized = tool_name.trim().to_ascii_lowercase();
    GUIDE_EXTRA_SAFE_TOOLS.contains(&normalized.as_str())
}

/// Canonicalizes a key name for OS-global shortcut and destructive-chord matching.
pub fn normalize_shortcut_key(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    let base = match lower.as_str() {
        "command" | "meta" | "super" | "win" | "⌘" | "leftcmd" | "rightcmd" | "rightwin"
        | "super_l" | "super_r" | "meta_l" | "meta_r" | "command_l" | "command_r" => "cmd",
        "alt" | "opt" | "⌥" | "leftoption" | "rightoption" | "rightalt" | "alt_l" | "alt_r"
        | "option_l" | "option_r" => "option",
        "ctrl" | "ctl" | "⌃" | "leftcontrol" | "rightcontrol" | "rightctrl" | "control_l"
        | "control_r" | "ctrl_l" | "ctrl_r" => "control",
        "⇧" | "leftshift" | "rightshift" | "shift_l" | "shift_r" => "shift",
        "esc" => "escape",
        "spacebar" | " " => "space",
        "del" => "forwarddelete",
        "backspace" | "bksp" => "delete",
        other => other,
    };
    base.to_string()
}

/// Parses a `+`-delimited hotkey string (`"Cmd+Space"`, `"Alt+Tab"`) into normalized keys.
pub fn parse_shortcut_combo(combo: &str) -> Vec<String> {
    combo
        .split('+')
        .map(normalize_shortcut_key)
        .filter(|k| !k.is_empty())
        .collect()
}

fn global_combos_for_os(os: &HostOs) -> &'static [&'static [&'static str]] {
    const MACOS: &[&[&str]] = &[
        &["cmd", "space"], &["cmd", "option", "space"], &["cmd", "tab"], &["cmd", "shift", "tab"],
    ];
    const WINDOWS: &[&[&str]] = &[
        &["cmd"], &["cmd", "s"], &["cmd", "r"], &["cmd", "tab"], &["control", "escape"],
        &["option", "tab"], &["option", "shift", "tab"],
    ];
    const LINUX: &[&[&str]] = &[
        &["cmd"], &["cmd", "space"], &["cmd", "tab"], &["option", "tab"],
        &["option", "shift", "tab"], &["option", "f2"],
    ];
    const OTHER: &[&[&str]] = &[
        &["cmd"], &["cmd", "space"], &["cmd", "tab"], &["control", "escape"],
        &["option", "tab"], &["option", "shift", "tab"], &["option", "f2"],
    ];
    match os {
        HostOs::MacOs => MACOS,
        HostOs::Windows => WINDOWS,
        HostOs::Linux => LINUX,
        HostOs::Other(_) => OTHER,
    }
}

/// Returns `true` when `keys` is a system-wide shortcut that cannot be delivered inside a
/// PID-scoped Background session on `os`.
pub fn is_background_global_shortcut(keys: &[String], os: &HostOs) -> bool {
    let normalized: BTreeSet<String> = keys
        .iter()
        .map(|k| normalize_shortcut_key(k))
        .filter(|k| !k.is_empty())
        .collect();
    if normalized.is_empty() {
        return false;
    }
    global_combos_for_os(os)
        .iter()
        .any(|c| c.len() == normalized.len() && c.iter().all(|k| normalized.contains(*k)))
}

/// Convenience wrapper checking a `+`-delimited hotkey string against [`is_background_global_shortcut`].
pub fn is_background_global_shortcut_str(combo: &str, os: &HostOs) -> bool {
    is_background_global_shortcut(&parse_shortcut_combo(combo), os)
}

/// Authoritative session state for interaction mode, privacy scope, consent, and history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CuaModeSessionState {
    mode: CuaInteractionMode,
    supported_modes: BTreeSet<CuaInteractionMode>,
    capture_scope: CapturePrivacyScope,
    drive_consent: bool,
    turn_busy: bool,
    turn_aborted_by_refusal: bool,
    mode_epoch: u64,
    mode_scoped_history: Vec<ModeHistoryEntry>,
    max_history_entries: usize,
    history_ttl_ms: u64,
}

impl Default for CuaModeSessionState {
    fn default() -> Self {
        let supported = [
            CuaInteractionMode::DryRun,
            CuaInteractionMode::Background,
            CuaInteractionMode::Drive,
            CuaInteractionMode::Guide,
        ]
        .into_iter()
        .collect();
        Self {
            mode: CuaInteractionMode::DryRun,
            supported_modes: supported,
            capture_scope: CapturePrivacyScope::Screen,
            drive_consent: false,
            turn_busy: false,
            turn_aborted_by_refusal: false,
            mode_epoch: 0,
            mode_scoped_history: Vec::new(),
            max_history_entries: DEFAULT_MODE_HISTORY_CAP,
            history_ttl_ms: DEFAULT_MODE_HISTORY_TTL_MS,
        }
    }
}

impl CuaModeSessionState {
    pub fn new(
        initial_mode: CuaInteractionMode,
        supported: impl IntoIterator<Item = CuaInteractionMode>,
        capture_scope: CapturePrivacyScope,
        drive_consent: bool,
    ) -> Result<Self, ModeTransitionError> {
        capture_scope.validate()?;
        let mut supported_modes: BTreeSet<CuaInteractionMode> = supported.into_iter().collect();
        supported_modes.insert(CuaInteractionMode::DryRun);
        let mut state = Self {
            mode: CuaInteractionMode::DryRun,
            supported_modes,
            capture_scope,
            drive_consent,
            ..Self::default()
        };
        state.set_mode(initial_mode)?;
        Ok(state)
    }

    pub const fn mode(&self) -> CuaInteractionMode { self.mode }
    pub fn supported_modes(&self) -> &BTreeSet<CuaInteractionMode> { &self.supported_modes }
    pub fn capture_scope(&self) -> &CapturePrivacyScope { &self.capture_scope }
    pub const fn drive_consent(&self) -> bool { self.drive_consent }
    pub const fn is_turn_busy(&self) -> bool { self.turn_busy }
    pub const fn is_turn_aborted(&self) -> bool { self.turn_aborted_by_refusal }
    pub const fn mode_epoch(&self) -> u64 { self.mode_epoch }

    pub fn set_capture_scope(&mut self, scope: CapturePrivacyScope) -> Result<(), ModeTransitionError> {
        if self.turn_busy {
            return Err(ModeTransitionError::BusyTurn);
        }
        scope.validate()?;
        self.capture_scope = scope;
        Ok(())
    }

    /// Transitions to `next` mode while idle; invalidates mode-scoped history on change.
    pub fn set_mode(&mut self, next: CuaInteractionMode) -> Result<bool, ModeTransitionError> {
        if self.turn_busy {
            return Err(ModeTransitionError::BusyTurn);
        }
        if !self.supported_modes.contains(&next) {
            return Err(ModeTransitionError::ModeUnavailable { mode: next.as_str() });
        }
        if next == CuaInteractionMode::Drive && !self.drive_consent {
            return Err(ModeTransitionError::DriveConsentRequired);
        }
        if self.mode == next {
            return Ok(false);
        }
        self.mode = next;
        self.mode_epoch = self.mode_epoch.saturating_add(1);
        self.turn_aborted_by_refusal = false;
        self.mode_scoped_history.clear();
        Ok(true)
    }

    /// Updates `drive_consent`. Revoking consent while in `Drive` stops any active turn and
    /// immediately reverts to `DryRun`, clearing mode-scoped history.
    pub fn set_drive_consent(&mut self, granted: bool) -> DriveConsentChange {
        self.drive_consent = granted;
        if !granted && self.mode == CuaInteractionMode::Drive {
            let stopped_active_turn = self.turn_busy;
            self.turn_busy = false;
            self.turn_aborted_by_refusal = true;
            self.mode = CuaInteractionMode::DryRun;
            self.mode_epoch = self.mode_epoch.saturating_add(1);
            self.mode_scoped_history.clear();
            DriveConsentChange { stopped_active_turn, reverted_to_dry_run: true }
        } else {
            DriveConsentChange { stopped_active_turn: false, reverted_to_dry_run: false }
        }
    }

    pub fn begin_turn(&mut self) -> Result<(), ModeTransitionError> {
        if self.turn_busy {
            return Err(ModeTransitionError::BusyTurn);
        }
        if self.mode == CuaInteractionMode::Drive && !self.drive_consent {
            return Err(ModeTransitionError::DriveConsentRequired);
        }
        self.turn_busy = true;
        self.turn_aborted_by_refusal = false;
        Ok(())
    }

    pub fn end_turn(&mut self) {
        self.turn_busy = false;
        self.turn_aborted_by_refusal = false;
    }

    /// Evaluates one parsed command verb against the active interaction mode.
    pub fn evaluate_verb(
        &mut self,
        verb: &str,
        press_keys: Option<&[String]>,
        os: &HostOs,
    ) -> ModeActionDecision {
        let norm_verb = verb.trim().to_ascii_lowercase();
        if self.turn_aborted_by_refusal {
            return ModeActionDecision::RefuseAndAbortTurn {
                code: "turn_aborted_after_refusal".into(),
                reason: "Skipped remaining commands in this turn after an earlier Background global-shortcut refusal.".into(),
            };
        }
        if self.mode == CuaInteractionMode::Drive && !self.drive_consent {
            self.turn_aborted_by_refusal = true;
            return ModeActionDecision::RefuseAndAbortTurn {
                code: "drive_consent_required".into(),
                reason: "Drive mode consent is not active; refusing foreground input.".into(),
            };
        }
        if self.mode == CuaInteractionMode::Guide && !is_guide_safe_verb(&norm_verb) {
            return ModeActionDecision::Refuse {
                code: "guide_mode".into(),
                reason: format!("Fabushi Guide mode never executes `{norm_verb}`. Point, annotate, or explain so the user can perform it."),
            };
        }
        if self.mode == CuaInteractionMode::Background
            && matches!(norm_verb.as_str(), "press" | "hotkey" | "key")
        {
            if let Some(keys) = press_keys {
                if is_background_global_shortcut(keys, os) {
                    self.turn_aborted_by_refusal = true;
                    return ModeActionDecision::RefuseAndAbortTurn {
                        code: "background_global_shortcut".into(),
                        reason: format!(
                            "Refused `{}` in Background mode: OS-global shortcuts do not reach the system. Remaining turn lines skipped; use `open \"App Name\"` instead.",
                            keys.join("+")
                        ),
                    };
                }
            }
        }
        ModeActionDecision::Allow
    }

    /// Evaluates a Fabushi tool invocation against the active interaction mode.
    pub fn evaluate_tool(
        &mut self,
        tool_name: &str,
        os: &HostOs,
        hotkey_combo: Option<&str>,
    ) -> ModeActionDecision {
        if self.turn_aborted_by_refusal {
            return ModeActionDecision::RefuseAndAbortTurn {
                code: "turn_aborted_after_refusal".into(),
                reason: "Remaining tool actions in this turn were skipped after an earlier refusal.".into(),
            };
        }
        if self.mode == CuaInteractionMode::Guide && !is_guide_safe_tool(tool_name) {
            return ModeActionDecision::Refuse {
                code: "guide_mode".into(),
                reason: format!("Fabushi Guide mode is annotation-only and refuses `{tool_name}`."),
            };
        }
        if self.mode == CuaInteractionMode::Background {
            if let Some(combo) = hotkey_combo {
                if is_background_global_shortcut_str(combo, os) {
                    self.turn_aborted_by_refusal = true;
                    return ModeActionDecision::RefuseAndAbortTurn {
                        code: "background_global_shortcut".into(),
                        reason: format!("Refused global shortcut `{combo}` in Background mode; aborting remainder of turn."),
                    };
                }
            }
        }
        if self.mode == CuaInteractionMode::Drive && !self.drive_consent {
            self.turn_aborted_by_refusal = true;
            return ModeActionDecision::RefuseAndAbortTurn {
                code: "drive_consent_required".into(),
                reason: "Drive mode requires explicit user consent.".into(),
            };
        }
        ModeActionDecision::Allow
    }

    pub fn record_history(
        &mut self,
        request: impl Into<String>,
        outcome: impl Into<String>,
        from_user: bool,
        now_ms: u64,
    ) {
        self.prune_history(now_ms);
        self.mode_scoped_history.push(ModeHistoryEntry {
            timestamp_ms: now_ms,
            mode: self.mode,
            request: request.into().chars().take(300).collect(),
            outcome: outcome.into().chars().take(400).collect(),
            from_user,
        });
        if self.mode_scoped_history.len() > self.max_history_entries {
            let excess = self.mode_scoped_history.len() - self.max_history_entries;
            self.mode_scoped_history.drain(0..excess);
        }
    }

    pub fn active_history(&mut self, now_ms: u64) -> &[ModeHistoryEntry] {
        self.prune_history(now_ms);
        &self.mode_scoped_history
    }

    pub fn clear_history(&mut self) {
        self.mode_scoped_history.clear();
    }

    fn prune_history(&mut self, now_ms: u64) {
        let mode = self.mode;
        let ttl = self.history_ttl_ms;
        self.mode_scoped_history
            .retain(|e| e.mode == mode && now_ms.saturating_sub(e.timestamp_ms) <= ttl);
    }
}

/// Tracks the set of external AI recipient vendors the user has consented to receive screen/audio/AX data.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VendorDisclosureConsent {
    consented_vendors: BTreeSet<String>,
}

impl VendorDisclosureConsent {
    pub fn new() -> Self { Self::default() }

    fn normalize_vendor(vendor: &str) -> String { vendor.trim().to_string() }

    pub fn consented_vendors(&self) -> &BTreeSet<String> { &self.consented_vendors }

    pub fn requires_disclosure_for(&self, vendor: &str) -> bool {
        let norm = Self::normalize_vendor(vendor);
        norm.is_empty() || !self.consented_vendors.contains(&norm)
    }

    pub fn missing_vendors(&self, vendors: &[&str]) -> Vec<String> {
        let mut missing = Vec::new();
        for &v in vendors {
            let norm = Self::normalize_vendor(v);
            if !norm.is_empty() && !self.consented_vendors.contains(&norm) && !missing.contains(&norm) {
                missing.push(norm);
            }
        }
        missing
    }

    pub fn grant(&mut self, vendor: &str) -> bool {
        let norm = Self::normalize_vendor(vendor);
        !norm.is_empty() && self.consented_vendors.insert(norm)
    }

    pub fn revoke(&mut self, vendor: &str) -> bool {
        self.consented_vendors.remove(&Self::normalize_vendor(vendor))
    }

    pub fn revoke_all(&mut self) { self.consented_vendors.clear(); }

    /// Plain-language disclosure banner using canonical Fabushi branding.
    pub fn disclosure_banner(vendor: &str, scope: &CapturePrivacyScope) -> String {
        let v = Self::normalize_vendor(vendor);
        match scope {
            CapturePrivacyScope::Screen => format!(
                "Fabushi sends your screen, your voice, and the text of the app you are using to {v} while it is running."
            ),
            CapturePrivacyScope::AppPrivate { app_name, .. } => format!(
                "Fabushi Private Mode sends only {app_name}'s windows, its accessibility text (never passwords), and your voice to {v} while it is running."
            ),
        }
    }

    /// Live status-bar indicator (`"Screen → OpenAI"` while active, idle label otherwise).
    pub fn status_label(&self, vendor: &str, active: bool) -> String {
        let v = Self::normalize_vendor(vendor);
        if active {
            format!("Screen → {v}")
        } else {
            format!("Shared with {v} when you ask")
        }
    }
}
