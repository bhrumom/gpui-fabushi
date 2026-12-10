//! Configurable input pacing, event-driven post-action damage settling,
//! and clipboard-guarded CJK / Unicode / IME text delivery helpers.
//!
//! Eliminates dropped clicks on macOS `NSButton` / Electron / Qt tracking loops
//! (`mouse_primer_ms = 12`, `click_gap_ms = 28`, `multi_click_gap_ms = 80`),
//! prevents premature mid-animation screenshots via event-driven damage settling
//! (up to `450ms`), and guarantees reliable Chinese/Unicode/multi-line input via
//! clipboard save -> write UTF-8 -> paste shortcut -> restore.

use crate::capture::CapturedFrame;
use crate::clipboard::ClipboardSyncEngine;
use crate::error::EngineResult;
use crate::is_headless_test_env;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

pub const MOUSE_PRIMER_ENV: &str = "FABUSHI_CUA_MOUSE_PRIMER_MS";
pub const CLICK_GAP_ENV: &str = "FABUSHI_CUA_CLICK_GAP_MS";
pub const MULTI_CLICK_GAP_ENV: &str = "FABUSHI_CUA_MULTI_CLICK_GAP_MS";
pub const KEY_GAP_ENV: &str = "FABUSHI_CUA_KEY_GAP_MS";
pub const DAMAGE_SETTLE_MAX_ENV: &str = "FABUSHI_CUA_DAMAGE_SETTLE_MAX_MS";
pub const CLIPBOARD_RESTORE_ENV: &str = "FABUSHI_CUA_CLIPBOARD_RESTORE_MS";

pub const DEFAULT_MOUSE_PRIMER_MS: u64 = 12;
pub const DEFAULT_CLICK_GAP_MS: u64 = 28;
pub const DEFAULT_MULTI_CLICK_GAP_MS: u64 = 80;
pub const DEFAULT_KEY_GAP_MS: u64 = 8;
pub const DEFAULT_WEBKIT_SETTLE_CAP_MS: u64 = 800;
pub const DEFAULT_DAMAGE_SETTLE_MAX_MS: u64 = 450;
pub const DEFAULT_DAMAGE_POLL_INTERVAL_MS: u64 = 45;
pub const DEFAULT_DAMAGE_STABLE_SAMPLES: u8 = 2;
pub const DEFAULT_CLIPBOARD_RESTORE_MS: u64 = 120;

/// Host-configurable pacing bounds for synthesized GUI input and post-action settling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputPacingConfig {
    /// Settle delay after initial `mouseMoved` primer before mouse-down (ms).
    pub mouse_primer_ms: u64,
    /// Hold duration between mouse-down and mouse-up (ms).
    pub click_gap_ms: u64,
    /// Gap between consecutive clicks in a double or triple click (ms).
    pub multi_click_gap_ms: u64,
    /// Hold duration between key-down and key-up (ms).
    pub key_gap_ms: u64,
    /// Hard cap on waiting for web/DOM focus settle after click (ms).
    pub webkit_focus_settle_ms: u64,
    /// Hard cap on event-driven post-action window damage settling (ms).
    pub damage_settle_max_ms: u64,
    /// Polling cadence for damage settling when native damage callbacks are unavailable (ms).
    pub damage_poll_interval_ms: u64,
    /// Consecutive identical frame hashes required after a change to declare settled.
    pub damage_stable_samples: u8,
    /// Delay after issuing paste shortcut before restoring the prior clipboard (ms).
    pub clipboard_paste_restore_ms: u64,
}

impl Default for InputPacingConfig {
    fn default() -> Self {
        Self {
            mouse_primer_ms: DEFAULT_MOUSE_PRIMER_MS,
            click_gap_ms: DEFAULT_CLICK_GAP_MS,
            multi_click_gap_ms: DEFAULT_MULTI_CLICK_GAP_MS,
            key_gap_ms: DEFAULT_KEY_GAP_MS,
            webkit_focus_settle_ms: DEFAULT_WEBKIT_SETTLE_CAP_MS,
            damage_settle_max_ms: DEFAULT_DAMAGE_SETTLE_MAX_MS,
            damage_poll_interval_ms: DEFAULT_DAMAGE_POLL_INTERVAL_MS,
            damage_stable_samples: DEFAULT_DAMAGE_STABLE_SAMPLES,
            clipboard_paste_restore_ms: DEFAULT_CLIPBOARD_RESTORE_MS,
        }
    }
}

impl InputPacingConfig {
    /// Reads optional host environment overrides and clamps every timing bound safely.
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Some(v) = parse_env_u64(MOUSE_PRIMER_ENV) {
            cfg.mouse_primer_ms = v;
        }
        if let Some(v) = parse_env_u64(CLICK_GAP_ENV) {
            cfg.click_gap_ms = v;
        }
        if let Some(v) = parse_env_u64(MULTI_CLICK_GAP_ENV) {
            cfg.multi_click_gap_ms = v;
        }
        if let Some(v) = parse_env_u64(KEY_GAP_ENV) {
            cfg.key_gap_ms = v;
        }
        if let Some(v) = parse_env_u64(DAMAGE_SETTLE_MAX_ENV) {
            cfg.damage_settle_max_ms = v;
        }
        if let Some(v) = parse_env_u64(CLIPBOARD_RESTORE_ENV) {
            cfg.clipboard_paste_restore_ms = v;
        }
        cfg.clamped()
    }

    pub fn clamped(self) -> Self {
        Self {
            mouse_primer_ms: self.mouse_primer_ms.clamp(2, 200),
            click_gap_ms: self.click_gap_ms.clamp(2, 200),
            multi_click_gap_ms: self.multi_click_gap_ms.clamp(10, 300),
            key_gap_ms: self.key_gap_ms.clamp(2, 120),
            webkit_focus_settle_ms: self.webkit_focus_settle_ms.min(5_000),
            damage_settle_max_ms: self.damage_settle_max_ms.min(2_000),
            damage_poll_interval_ms: self.damage_poll_interval_ms.clamp(15, 200),
            damage_stable_samples: self.damage_stable_samples.clamp(1, 5),
            clipboard_paste_restore_ms: self.clipboard_paste_restore_ms.clamp(30, 500),
        }
    }

    pub fn mouse_primer_duration(&self) -> Duration {
        Duration::from_millis(self.clamped().mouse_primer_ms)
    }

    pub fn click_gap_duration(&self) -> Duration {
        Duration::from_millis(self.clamped().click_gap_ms)
    }

    pub fn multi_click_gap_duration(&self) -> Duration {
        Duration::from_millis(self.clamped().multi_click_gap_ms)
    }

    pub fn key_gap_duration(&self) -> Duration {
        Duration::from_millis(self.clamped().key_gap_ms)
    }

    pub fn clipboard_restore_duration(&self) -> Duration {
        Duration::from_millis(self.clamped().clipboard_paste_restore_ms)
    }
}

fn parse_env_u64(key: &str) -> Option<u64> {
    std::env::var(key).ok()?.trim().parse::<u64>().ok()
}

/// Sleeps for `duration` on real interactive hosts and is an instant no-op in headless test mode.
#[inline]
pub fn pace_sleep_blocking(duration: Duration) {
    if !is_headless_test_env() && !duration.is_zero() {
        std::thread::sleep(duration);
    }
}

/// Returns `true` when `text` should be delivered via clipboard save -> paste -> restore
/// rather than raw per-keystroke synthetic events (covers CJK/Unicode/IME, multi-line text,
/// and long strings where per-key events risk IME corruption or dropped characters).
pub fn needs_clipboard_paste(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    text.chars().any(|ch| !ch.is_ascii() || ch == '\n' || ch == '\r')
        || text.chars().count() > 32
}

/// Executes a clipboard-guarded paste delivery:
/// 1. Reads and saves existing clipboard text (if any).
/// 2. Writes `text` to the host clipboard.
/// 3. Invokes `trigger_paste` (e.g. `Cmd+V` on macOS or `Ctrl+V` on Windows/Linux).
/// 4. Waits `restore_delay` so the target app finishes reading the pasteboard.
/// 5. Restores the prior clipboard text (best-effort, never overwrites error from paste).
pub fn paste_text_via_clipboard_guarded<F>(
    clipboard: &ClipboardSyncEngine,
    text: &str,
    restore_delay: Duration,
    trigger_paste: F,
) -> EngineResult<()>
where
    F: FnOnce() -> EngineResult<()>,
{
    let previous_text = clipboard.read_text().ok().flatten();
    clipboard.write_text(text)?;
    // Brief yield so OS pasteboard server publishes the change before Cmd+V / Ctrl+V arrives.
    pace_sleep_blocking(Duration::from_millis(16));
    let paste_res = trigger_paste();
    pace_sleep_blocking(restore_delay);
    if let Some(prev) = previous_text {
        let _ = clipboard.write_text(&prev);
    }
    paste_res
}

/// Single frame-hash sample returned by a damage-settle probe closure.
#[derive(Debug, Clone)]
pub struct DamageSample {
    pub frame_hash: u64,
    pub frame: Option<CapturedFrame>,
}

/// Result of event-driven post-action damage settling.
#[derive(Debug, Clone)]
pub struct DamageSettleOutcome {
    pub settled: bool,
    pub changed: bool,
    pub elapsed_ms: u64,
    pub samples_checked: u8,
    pub final_hash: Option<u64>,
    pub final_frame: Option<CapturedFrame>,
}

/// Waits asynchronously until a window's visual output changes from `baseline_hash`
/// and stabilizes for `config.damage_stable_samples` consecutive probes, or until
/// `config.damage_settle_max_ms` elapses.
///
/// In headless tests, runs one synchronous probe pass without sleeping so tests remain fast
/// and deterministic.
pub async fn wait_for_damage_settle<F>(
    baseline_hash: Option<u64>,
    config: InputPacingConfig,
    mut probe: F,
) -> DamageSettleOutcome
where
    F: FnMut() -> Option<DamageSample>,
{
    let cfg = config.clamped();
    let started = Instant::now();
    if cfg.damage_settle_max_ms == 0 {
        let sample = probe();
        let final_hash = sample.as_ref().map(|s| s.frame_hash);
        let changed = match (baseline_hash, final_hash) {
            (Some(before), Some(after)) => before != after,
            _ => false,
        };
        return DamageSettleOutcome {
            settled: true,
            changed,
            elapsed_ms: started.elapsed().as_millis() as u64,
            samples_checked: u8::from(sample.is_some()),
            final_hash,
            final_frame: sample.and_then(|s| s.frame),
        };
    }

    let headless = is_headless_test_env();
    let deadline = started + Duration::from_millis(cfg.damage_settle_max_ms);
    let poll_interval = Duration::from_millis(cfg.damage_poll_interval_ms);
    let max_iterations: u8 = if headless {
        cfg.damage_stable_samples.saturating_add(2)
    } else {
        ((cfg.damage_settle_max_ms / cfg.damage_poll_interval_ms).clamp(1, 40) as u8)
            .saturating_add(1)
    };

    let mut samples_checked = 0u8;
    let mut prev_hash = baseline_hash;
    let mut changed = false;
    let mut stable_streak = 0u8;
    let mut final_hash: Option<u64> = None;
    let mut final_frame: Option<CapturedFrame> = None;

    for idx in 0..max_iterations {
        if !headless && idx > 0 {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            tokio::time::sleep(poll_interval.min(remaining)).await;
        }

        let Some(sample) = probe() else {
            break;
        };
        samples_checked = samples_checked.saturating_add(1);
        let h = sample.frame_hash;

        if let Some(base) = baseline_hash {
            if h != base {
                changed = true;
            }
        }
        if prev_hash == Some(h) {
            stable_streak = stable_streak.saturating_add(1);
        } else {
            stable_streak = 1;
        }
        prev_hash = Some(h);
        final_hash = Some(h);
        if sample.frame.is_some() {
            final_frame = sample.frame;
        }

        if changed && stable_streak >= cfg.damage_stable_samples {
            return DamageSettleOutcome {
                settled: true,
                changed: true,
                elapsed_ms: started.elapsed().as_millis() as u64,
                samples_checked,
                final_hash,
                final_frame,
            };
        }

        // If baseline was unknown, settle as soon as consecutive hashes stabilize.
        if baseline_hash.is_none() && stable_streak >= cfg.damage_stable_samples {
            return DamageSettleOutcome {
                settled: true,
                changed: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
                samples_checked,
                final_hash,
                final_frame,
            };
        }
    }

    DamageSettleOutcome {
        settled: stable_streak >= cfg.damage_stable_samples,
        changed,
        elapsed_ms: started.elapsed().as_millis() as u64,
        samples_checked,
        final_hash,
        final_frame,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pacing_config_clamps_bounds_and_detects_cjk_clipboard_paste() {
        let clamped = InputPacingConfig {
            mouse_primer_ms: 0,
            click_gap_ms: 9999,
            multi_click_gap_ms: 1,
            key_gap_ms: 500,
            webkit_focus_settle_ms: 20_000,
            damage_settle_max_ms: 90_000,
            damage_poll_interval_ms: 1,
            damage_stable_samples: 0,
            clipboard_paste_restore_ms: 999,
        }
        .clamped();
        assert_eq!(clamped.mouse_primer_ms, 2);
        assert_eq!(clamped.click_gap_ms, 200);
        assert_eq!(clamped.multi_click_gap_ms, 10);
        assert_eq!(clamped.key_gap_ms, 120);
        assert_eq!(clamped.webkit_focus_settle_ms, 5_000);
        assert_eq!(clamped.damage_settle_max_ms, 2_000);
        assert_eq!(clamped.damage_poll_interval_ms, 15);
        assert_eq!(clamped.damage_stable_samples, 1);
        assert_eq!(clamped.clipboard_paste_restore_ms, 500);

        assert!(!needs_clipboard_paste(""));
        assert!(!needs_clipboard_paste("hello world"));
        assert!(needs_clipboard_paste("你好世界"));
        assert!(needs_clipboard_paste("line1\nline2"));
        assert!(needs_clipboard_paste("this string is definitely longer than thirty-two ascii chars"));
    }

    #[test]
    fn clipboard_guarded_paste_writes_and_restores_previous_text() {
        let clip = ClipboardSyncEngine::headless("test");
        clip.write_text("original clipboard").expect("seed");

        let mut pasted = String::new();
        paste_text_via_clipboard_guarded(&clip, "微信你好 👋", Duration::from_millis(120), || {
            pasted = clip.read_text()?.unwrap_or_default();
            Ok(())
        })
        .expect("guarded paste succeeds");

        assert_eq!(pasted, "微信你好 👋");
        assert_eq!(
            clip.read_text().expect("read restored").as_deref(),
            Some("original clipboard")
        );
    }

    #[tokio::test]
    async fn damage_settle_stops_early_once_change_stabilizes() {
        let hashes = [100u64, 200, 200, 300];
        let mut idx = 0usize;
        let outcome = wait_for_damage_settle(Some(100), InputPacingConfig::default(), || {
            let h = *hashes.get(idx)?;
            idx += 1;
            Some(DamageSample {
                frame_hash: h,
                frame: None,
            })
        })
        .await;
        assert!(outcome.settled);
        assert!(outcome.changed);
        assert_eq!(outcome.final_hash, Some(200));
        assert_eq!(outcome.samples_checked, 3);
    }
}
