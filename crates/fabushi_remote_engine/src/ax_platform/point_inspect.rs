//! Read-only cross-platform OS Accessibility point hit-testing and permission probing
//! for Fabushi Point and Chat (指向提问).
//!
//! Explicitly excludes Fabushi's own overlay process (`exclude_pid`) so hovering over
//! third-party apps beneath a full-screen transparent overlay resolves the real target
//! window and underlying accessibility element across macOS, Windows, and Linux.

use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Hard wall-clock budget for a single point inspection call so hover stays responsive.
pub(crate) const POINT_INSPECT_BUDGET: Duration = Duration::from_millis(200);
/// Maximum number of distinct larger ancestor bounding boxes collected for scroll/arrow expansion.
pub(crate) const MAX_ANCESTORS: usize = 6;
/// Maximum character count for compact UI hover badge snippets.
pub(crate) const MAX_SNIPPET_CHARS: usize = 120;
/// Maximum UTF-8 byte length for aggregated accessibility text context.
pub(crate) const MAX_AX_TEXT_BYTES: usize = 4096;

/// Ancestor accessibility container above the hovered leaf element (for scroll / ↑ / ↓ expansion).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PointInspectAncestor {
    pub role: String,
    pub snippet: String,
    /// `[x, y, w, h]` in logical screen coordinates.
    pub bounds: [f32; 4],
}

/// Read-only semantic & geometric inspection snapshot for a screen point beneath Fabushi's overlay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PointInspectResult {
    pub app_name: String,
    pub process_or_bundle: String,
    pub pid: u32,
    pub window_id: Option<u64>,
    pub window_title: String,
    pub browser_url: Option<String>,
    pub role: String,
    pub snippet: String,
    pub ax_text: String,
    /// `[x, y, w, h]` in logical screen coordinates.
    pub bounds: [f32; 4],
    /// Enclosing top-level window `[x, y, w, h]` in logical screen coordinates.
    pub window_bounds: Option<[f32; 4]>,
    pub ancestors: Vec<PointInspectAncestor>,
    pub ax_available: bool,
}

/// Honest OS permission status for Point and Chat screen capture and accessibility inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PointPermissionStatus {
    pub screen_recording_granted: bool,
    pub accessibility_granted: bool,
    pub platform: &'static str,
}

/// Probes OS screen recording and accessibility permissions honestly without fabricating grants.
///
/// - macOS: queries `CGPreflightScreenCaptureAccess` and `AXIsProcessTrusted`.
/// - Windows / Linux: no preflight privacy gate exists at the OS layer, so reports `true`.
pub fn probe_point_permissions() -> PointPermissionStatus {
    #[cfg(target_os = "macos")]
    {
        PointPermissionStatus {
            screen_recording_granted: crate::macos_permissions::preflight_screen_capture_access(),
            accessibility_granted: crate::macos_permissions::is_accessibility_trusted(),
            platform: std::env::consts::OS,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        PointPermissionStatus {
            screen_recording_granted: true,
            accessibility_granted: true,
            platform: std::env::consts::OS,
        }
    }
}

/// Performs read-only OS-native point inspection at logical screen coordinates `(screen_x, screen_y)`,
/// explicitly skipping any window owned by `exclude_pid` (Fabushi's transparent overlay).
///
/// Always bounded by a hard `200ms` wall-clock deadline and degrades gracefully to enclosing
/// top-level window bounds when Accessibility permissions or bridges are unavailable.
pub fn inspect_element_at_point(
    screen_x: f64,
    screen_y: f64,
    exclude_pid: u32,
) -> Option<PointInspectResult> {
    if !screen_x.is_finite() || !screen_y.is_finite() || crate::is_headless_test_env() {
        return None;
    }

    #[cfg(target_os = "macos")]
    {
        crate::ax_platform::macos::inspect_element_at_point(screen_x, screen_y, exclude_pid)
    }
    #[cfg(target_os = "windows")]
    {
        crate::ax_platform::windows::inspect_element_at_point(screen_x, screen_y, exclude_pid)
    }
    #[cfg(target_os = "linux")]
    {
        crate::ax_platform::linux::inspect_element_at_point(screen_x, screen_y, exclude_pid)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = (screen_x, screen_y, exclude_pid);
        None
    }
}

/// Sanitizes untrusted UI text into a single-line compact snippet bounded by `max_chars`.
pub(crate) fn sanitize_snippet(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut cleaned = String::with_capacity(raw.len().min(max_chars.saturating_mul(4)));
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(ch);
            prev_space = false;
        }
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let char_count = trimmed.chars().count();
    if char_count <= max_chars {
        return trimmed.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = trimmed.chars().take(keep).collect();
    while out.ends_with(' ') {
        out.pop();
    }
    out.push('…');
    out
}

/// Truncates a string cleanly on a UTF-8 character boundary to at most `max_bytes`.
pub(crate) fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    if max_bytes == 0 {
        return String::new();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    input[..end].to_string()
}

/// Aggregates labeled accessibility text fields into a bounded, deduplicated UTF-8 summary.
pub(crate) fn compose_ax_text(parts: &[(&str, &str)], max_bytes: usize) -> String {
    let mut seen: Vec<String> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    for &(_label, raw) in parts {
        let normalized = sanitize_snippet(raw, max_bytes);
        if normalized.is_empty() {
            continue;
        }
        if seen.iter().any(|prev| prev == &normalized) {
            continue;
        }
        seen.push(normalized.clone());
        lines.push(normalized);
    }
    let joined = lines.join("\n");
    truncate_utf8_bytes(&joined, max_bytes)
}

/// Validates and sanitizes an optional browser/document URL reported by OS accessibility APIs.
pub(crate) fn sanitize_browser_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let looks_like_url = lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("file://")
        || lower.starts_with("about:")
        || lower.starts_with("chrome://")
        || lower.starts_with("edge://")
        || lower.starts_with("arc://")
        || lower.starts_with("safari-");
    if !looks_like_url {
        return None;
    }
    Some(truncate_utf8_bytes(trimmed, 2048))
}

/// Validates that a `[x, y, w, h]` rectangle has finite coordinates and positive dimensions.
pub(crate) fn normalize_bounds_f32(bounds: [f32; 4]) -> Option<[f32; 4]> {
    let [x, y, w, h] = bounds;
    if x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.5 && h > 0.5 {
        Some([x, y, w, h])
    } else {
        None
    }
}

/// Returns `true` when `(x, y)` lies inside half-open `[bx, bx + bw) × [by, by + bh)`.
pub(crate) fn point_in_bounds(bounds: [f32; 4], x: f64, y: f64) -> bool {
    let Some([bx, by, bw, bh]) = normalize_bounds_f32(bounds) else {
        return false;
    };
    x >= f64::from(bx)
        && y >= f64::from(by)
        && x < f64::from(bx) + f64::from(bw)
        && y < f64::from(by) + f64::from(bh)
}

/// Returns `true` when `candidate` is a meaningfully larger distinct enclosing container
/// compared to `prev` (avoiding duplicate wrapper frames during scroll / arrow expansion).
pub(crate) fn is_distinct_larger_ancestor(candidate: [f32; 4], prev: [f32; 4]) -> bool {
    let Some([cx, cy, cw, ch]) = normalize_bounds_f32(candidate) else {
        return false;
    };
    let [px, py, pw, ph] = prev;
    let cand_area = f64::from(cw) * f64::from(ch);
    let prev_area = f64::from(pw.max(0.0)) * f64::from(ph.max(0.0));
    if prev_area <= 0.0 {
        return true;
    }
    let delta_dim = (cw - pw).abs() >= 8.0 || (ch - ph).abs() >= 8.0;
    let delta_origin = (cx - px).abs() >= 4.0 || (cy - py).abs() >= 4.0;
    (delta_dim || delta_origin) && cand_area >= prev_area * 1.02
}

/// Builds a graceful window-level fallback `PointInspectResult` when Accessibility is unavailable,
/// untrusted, or timed out while hovering over an on-screen window.
pub(crate) fn fallback_window_result(
    app_name: String,
    process_or_bundle: String,
    pid: u32,
    window_id: Option<u64>,
    window_title: String,
    window_bounds: [f32; 4],
    ax_available: bool,
) -> PointInspectResult {
    let clean_title = sanitize_snippet(&window_title, MAX_SNIPPET_CHARS);
    let snippet = if clean_title.is_empty() {
        sanitize_snippet(&app_name, MAX_SNIPPET_CHARS)
    } else {
        clean_title.clone()
    };
    PointInspectResult {
        app_name,
        process_or_bundle,
        pid,
        window_id,
        window_title: clean_title.clone(),
        browser_url: None,
        role: "window".to_string(),
        snippet,
        ax_text: clean_title,
        bounds: window_bounds,
        window_bounds: Some(window_bounds),
        ancestors: Vec::new(),
        ax_available,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_snippet_collapses_control_chars_and_truncates_utf8() {
        assert_eq!(
            sanitize_snippet("  Launch\t\nreview\r\n  notes  ", 64),
            "Launch review notes"
        );
        assert_eq!(sanitize_snippet("   \n\t\0  ", 32), "");
        assert_eq!(sanitize_snippet("你好世界指向提问测试文本", 5), "你好世界…");
        assert_eq!(sanitize_snippet("short", 5), "short");
    }

    #[test]
    fn compose_ax_text_deduplicates_and_respects_byte_cap() {
        let text = compose_ax_text(
            &[
                ("title", "Launch review"),
                ("value", "Launch review"),
                ("description", "Calendar event at 2:00 PM"),
            ],
            256,
        );
        assert_eq!(text, "Launch review\nCalendar event at 2:00 PM");

        let capped = compose_ax_text(&[("body", "中文测试文本内容非常长")], 10);
        assert!(capped.len() <= 10);
        assert!(std::str::from_utf8(capped.as_bytes()).is_ok());
    }

    #[test]
    fn sanitize_browser_url_accepts_web_urls_and_rejects_noise() {
        assert_eq!(
            sanitize_browser_url("  https://example.com/docs?q=1  "),
            Some("https://example.com/docs?q=1".to_string())
        );
        assert_eq!(
            sanitize_browser_url("file:///Users/demo/sheet.csv"),
            Some("file:///Users/demo/sheet.csv".to_string())
        );
        assert_eq!(sanitize_browser_url("not a url"), None);
        assert_eq!(sanitize_browser_url("https://bad.example/\ninjection"), None);
    }

    #[test]
    fn distinct_larger_ancestor_filters_identical_wrappers_and_keeps_containers() {
        let cell = [100.0, 200.0, 120.0, 28.0];
        let same_wrapper = [100.0, 200.0, 120.0, 28.0];
        let tiny_pad = [99.0, 199.0, 122.0, 30.0];
        let two_px_pad = [98.0, 198.0, 124.0, 32.0];
        let row = [100.0, 200.0, 720.0, 28.0];
        let table = [80.0, 120.0, 800.0, 460.0];
        let content_pane = [0.0, 28.0, 1400.0, 872.0];
        let full_window = [0.0, 0.0, 1400.0, 900.0];

        assert!(!is_distinct_larger_ancestor(same_wrapper, cell));
        assert!(!is_distinct_larger_ancestor(tiny_pad, cell));
        assert!(!is_distinct_larger_ancestor(two_px_pad, cell));
        assert!(is_distinct_larger_ancestor(row, cell));
        assert!(is_distinct_larger_ancestor(table, row));
        assert!(is_distinct_larger_ancestor(full_window, content_pane));
    }

    #[test]
    fn point_in_bounds_and_fallback_window_result_behave_cleanly() {
        let win = [10.0, 20.0, 800.0, 600.0];
        assert!(point_in_bounds(win, 10.0, 20.0));
        assert!(point_in_bounds(win, 400.0, 300.0));
        assert!(!point_in_bounds(win, 810.0, 300.0));
        assert!(!point_in_bounds([0.0, 0.0, 0.0, 100.0], 0.0, 0.0));

        let res = fallback_window_result(
            "Calendar".to_string(),
            "com.apple.iCal".to_string(),
            4242,
            Some(99),
            "  December 2026\n".to_string(),
            win,
            false,
        );
        assert_eq!(res.role, "window");
        assert_eq!(res.snippet, "December 2026");
        assert_eq!(res.window_bounds, Some(win));
        assert!(!res.ax_available);
        assert!(res.ancestors.is_empty());
    }

    #[test]
    fn probe_point_permissions_returns_platform_name() {
        let status = probe_point_permissions();
        assert_eq!(status.platform, std::env::consts::OS);
        assert!(status.screen_recording_granted);
        assert!(status.accessibility_granted);
    }

    #[test]
    fn inspect_element_at_point_is_headless_safe() {
        assert!(inspect_element_at_point(100.0, 100.0, std::process::id()).is_none());
        assert!(inspect_element_at_point(f64::NAN, 100.0, 0).is_none());
    }
}
