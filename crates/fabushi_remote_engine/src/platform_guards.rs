//! Pure-Rust cross-platform security & reliability guards for native OS CUA drivers
//! (Linux X11/Wayland/AT-SPI, Windows UWP/UIA/HookPump, macOS/Electron AX settle,
//! all-layer privacy-safe occlusion detection, and private-mode RGBA pixel masking).
//!
//! All decision logic in this module is OS-independent and unit-tested on Linux, macOS,
//! and Windows CI without requiring live display servers.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// ──────────────────────────────────────────────────────────────────────────────
// 1. Linux X11 Composite + Damage Paint Tracker
// ──────────────────────────────────────────────────────────────────────────────

/// Rectangle `[x, y, width, height]` in window or screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl GuardRect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn from_array(a: [i32; 4]) -> Self {
        Self {
            x: a[0],
            y: a[1],
            width: a[2],
            height: a[3],
        }
    }

    pub const fn to_array(self) -> [i32; 4] {
        [self.x, self.y, self.width, self.height]
    }

    pub const fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.width)
    }

    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.height)
    }

    pub const fn contains_point(self, px: i32, py: i32) -> bool {
        !self.is_empty() && px >= self.x && py >= self.y && px < self.right() && py < self.bottom()
    }

    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
    }

    pub fn covers(self, target: Self) -> bool {
        !self.is_empty()
            && !target.is_empty()
            && self.x <= target.x
            && self.y <= target.y
            && self.right() >= target.right()
            && self.bottom() >= target.bottom()
    }
}

#[derive(Debug, Clone)]
struct CompositeWindowPaintState {
    width: u32,
    height: u32,
    mapped: bool,
    damaged_bounds: Option<GuardRect>,
    fully_painted: bool,
    generation: u64,
}

/// Tracks X11 Composite-redirected window damage coverage so newly mapped, remapped,
/// or resized offscreen pixmaps (which X11 seeds with overlapping foreign screen content!)
/// are NEVER read or emitted until Damage has covered 100% of the client area AND no
/// resize/unmap raced the pixmap read (`keep_painted`).
#[derive(Debug, Default)]
pub struct CompositePaintTracker {
    windows: HashMap<u32, CompositeWindowPaintState>,
}

impl CompositePaintTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or resets a redirected X11 window (`width x height`), starting unpainted.
    pub fn register_window(&mut self, xid: u32, width: u32, height: u32) {
        let next_gen = self
            .windows
            .get(&xid)
            .map(|s| s.generation.saturating_add(1))
            .unwrap_or(1);
        self.windows.insert(
            xid,
            CompositeWindowPaintState {
                width,
                height,
                mapped: true,
                damaged_bounds: None,
                fully_painted: false,
                generation: next_gen,
            },
        );
    }

    /// Resets painted state on `MapNotify` (pixmap contents are re-seeded by X11 on map).
    pub fn on_map_notify(&mut self, xid: u32, width: u32, height: u32) {
        self.register_window(xid, width, height);
    }

    /// Marks the window unmapped and unpainted on `UnmapNotify`, bumping its generation.
    pub fn on_unmap_notify(&mut self, xid: u32) {
        if let Some(st) = self.windows.get_mut(&xid) {
            st.mapped = false;
            st.damaged_bounds = None;
            st.fully_painted = false;
            st.generation = st.generation.saturating_add(1);
        }
    }

    /// Handles `ConfigureNotify`: resets painted coverage and bumps generation ONLY if
    /// dimensions actually changed (pure moves preserve redirected backing-store pixels).
    pub fn on_configure_notify(&mut self, xid: u32, new_width: u32, new_height: u32) -> bool {
        let Some(st) = self.windows.get_mut(&xid) else {
            self.register_window(xid, new_width, new_height);
            return true;
        };
        if st.width != new_width || st.height != new_height {
            st.width = new_width;
            st.height = new_height;
            st.damaged_bounds = None;
            st.fully_painted = false;
            st.generation = st.generation.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// Records a Damage `BOUNDING_BOX` rectangle (window-local coordinates) and returns
    /// whether the full client area `(0, 0, width, height)` is now covered.
    pub fn record_damage(&mut self, xid: u32, damage_rect: GuardRect) -> bool {
        let Some(st) = self.windows.get_mut(&xid) else {
            return false;
        };
        if !st.mapped || st.width == 0 || st.height == 0 || damage_rect.is_empty() {
            return false;
        }
        let merged = match st.damaged_bounds {
            Some(prev) => prev.union(damage_rect),
            None => damage_rect,
        };
        st.damaged_bounds = Some(merged);
        let full_client = GuardRect::new(0, 0, st.width as i32, st.height as i32);
        if merged.covers(full_client) {
            st.fully_painted = true;
        }
        st.fully_painted
    }

    /// Returns `true` iff the window is currently mapped and 100% painted since its last
    /// map or resize.
    pub fn is_fully_painted(&self, xid: u32) -> bool {
        self.windows
            .get(&xid)
            .is_some_and(|st| st.mapped && st.fully_painted && st.width > 0 && st.height > 0)
    }

    /// Captures the pre-read generation token when the window is safe to read.
    pub fn snapshot_generation(&self, xid: u32) -> Option<u64> {
        self.windows
            .get(&xid)
            .filter(|st| st.mapped && st.fully_painted && st.width > 0 && st.height > 0)
            .map(|st| st.generation)
    }

    /// Post-read validation: call AFTER pumping X11 events following a pixmap read.
    /// Returns `true` ONLY if the window stayed mapped, fully painted, and at the exact
    /// same `pre_read_generation` (discarding frames raced by a mid-read resize or unmap).
    pub fn keep_painted(&self, xid: u32, pre_read_generation: u64) -> bool {
        self.windows.get(&xid).is_some_and(|st| {
            st.mapped
                && st.fully_painted
                && st.generation == pre_read_generation
                && st.width > 0
                && st.height > 0
        })
    }

    pub fn remove_window(&mut self, xid: u32) {
        self.windows.remove(&xid);
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// 2. Linux AT-SPI & Wayland Private-Mode Guards
// ──────────────────────────────────────────────────────────────────────────────

/// Numeric AT-SPI2 `ATSPI_ROLE_PASSWORD_TEXT` (`40`).
pub const ATSPI_ROLE_PASSWORD_TEXT: u32 = 40;

/// Whitelisted AT-SPI2 press action verbs (NEVER fall back to blind action index 0).
pub const ATSPI_WHITELISTED_PRESS_ACTIONS: &[&str] = &[
    "click", "press", "activate", "toggle", "jump", "open",
];

/// Checks BOTH numeric AT-SPI role ID (`40`) AND role name so localized role strings
/// (e.g. French/Chinese/Japanese AT-SPI locales) can NEVER bypass password redaction.
pub fn is_atspi_password_role(role_id: u32, role_name: &str) -> bool {
    if role_id == ATSPI_ROLE_PASSWORD_TEXT {
        return true;
    }
    let norm = role_name.trim().to_ascii_lowercase();
    matches!(norm.as_str(), "password text" | "password_text" | "password")
}

/// Returns `true` iff `name` is in the strict AT-SPI2 press-action whitelist.
pub fn is_whitelisted_press_action(name: &str) -> bool {
    let norm = name.trim().to_ascii_lowercase();
    ATSPI_WHITELISTED_PRESS_ACTIONS.contains(&norm.as_str())
}

/// Selects the safest whitelisted AT-SPI2 action index for `requested` (`press`/`toggle`/`select`).
/// Returns `None` instead of blind action `0` when no whitelisted action matches!
pub fn pick_whitelisted_atspi_action_index(actions: &[String], requested: &str) -> Option<i32> {
    let preferred: &[&str] = match requested.trim().to_ascii_lowercase().as_str() {
        "toggle" => &["toggle", "click", "press", "activate"],
        "select" => &["select", "click", "press", "activate"],
        _ => ATSPI_WHITELISTED_PRESS_ACTIONS,
    };
    for wanted in preferred {
        if let Some((idx, _)) = actions
            .iter()
            .enumerate()
            .find(|(_, a)| a.trim().eq_ignore_ascii_case(wanted))
        {
            return i32::try_from(idx).ok();
        }
    }
    None
}

/// Wayland `org.freedesktop.portal.ScreenCast` source type selected by the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaylandSourceType {
    /// Bit 1: full monitor capture.
    Monitor,
    /// Bit 2: single window capture.
    Window,
    /// Bit 4: virtual monitor stream.
    Virtual,
    Unknown(u32),
}

impl WaylandSourceType {
    pub const fn from_portal_bit(bit: u32) -> Self {
        match bit {
            1 => Self::Monitor,
            2 => Self::Window,
            4 => Self::Virtual,
            other => Self::Unknown(other),
        }
    }
}

/// Fail-closed Wayland ScreenCast source validator refusing monitor sources in Private mode.
pub struct WaylandPrivateSourceCheck;

impl WaylandPrivateSourceCheck {
    pub fn validate(private_mode: bool, source: WaylandSourceType) -> Result<(), String> {
        if !private_mode {
            return Ok(());
        }
        match source {
            WaylandSourceType::Window => Ok(()),
            WaylandSourceType::Monitor => Err(
                "Wayland Private mode requires a Window ScreenCast source; refusing full Monitor source"
                    .to_string(),
            ),
            WaylandSourceType::Virtual => Err(
                "Wayland Private mode requires a Window ScreenCast source; refusing Virtual display source"
                    .to_string(),
            ),
            WaylandSourceType::Unknown(raw) => Err(format!(
                "Wayland Private mode refuses unrecognized ScreenCast source_type={raw}"
            )),
        }
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// 3. Windows UWP Owner Verification, UIA Fail-Closed Password & Hook Pump Guards
// ──────────────────────────────────────────────────────────────────────────────

/// Metadata describing a Windows top-level window and optional UWP `CoreWindow` child.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UwpWindowInfo {
    pub class_name: String,
    pub frame_pid: u32,
    pub frame_image_path: String,
    pub core_window_pid: Option<u32>,
}

/// Verifies that `image_path` refers strictly to `ApplicationFrameHost.exe` so an arbitrary
/// Win32 process spoofing the `ApplicationFrameWindow` class cannot hijack ownership checks.
pub fn is_application_frame_host_image(image_path: &str) -> bool {
    let trimmed = image_path.trim().trim_matches('"');
    let basename = trimmed.rsplit(['\\', '/']).next().unwrap_or("");
    basename.eq_ignore_ascii_case("applicationframehost.exe")
}

/// Resolves the true owning PID of a Windows window, re-attributing `ApplicationFrameWindow`
/// to its `Windows.UI.Core.CoreWindow` child ONLY when the frame host image is verified
/// `ApplicationFrameHost.exe`.
pub fn resolve_uwp_window_owner(info: &UwpWindowInfo) -> u32 {
    if info.class_name.eq_ignore_ascii_case("ApplicationFrameWindow")
        && is_application_frame_host_image(&info.frame_image_path)
    {
        if let Some(core_pid) = info.core_window_pid.filter(|&p| p != 0) {
            return core_pid;
        }
    }
    info.frame_pid
}

/// Fail-closed UIA password check: when `UIA_IsPasswordPropertyId` cannot be read (`None`),
/// treats the control as a password field (`true`) so credentials are NEVER leaked.
#[inline]
pub const fn uia_is_password_fail_closed(is_password: Option<bool>) -> bool {
    match is_password {
        Some(flag) => flag,
        None => true,
    }
}

/// Ordered Windows UIA press-action pattern ladder:
/// `Invoke -> Toggle -> SelectionItem -> ExpandCollapse -> SetFocus -> LegacyIAccessible`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiaActionPattern {
    Invoke,
    Toggle,
    SelectionItem,
    ExpandCollapse,
    SetFocus,
    LegacyIAccessible,
}

/// Capabilities reported by a Windows UIA element for press-action dispatch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiaElementPatternCaps {
    pub has_invoke: bool,
    pub has_toggle: bool,
    pub has_selection_item: bool,
    pub has_expand_collapse: bool,
    pub is_focusable_edit: bool,
    pub has_legacy_iaccessible: bool,
}

/// Deterministic Windows UIA action pattern ladder selector.
pub struct UiaActionPatternLadder;

impl UiaActionPatternLadder {
    pub const ORDER: &'static [UiaActionPattern] = &[
        UiaActionPattern::Invoke,
        UiaActionPattern::Toggle,
        UiaActionPattern::SelectionItem,
        UiaActionPattern::ExpandCollapse,
        UiaActionPattern::SetFocus,
        UiaActionPattern::LegacyIAccessible,
    ];

    pub const fn select_for_press(caps: UiaElementPatternCaps) -> Option<UiaActionPattern> {
        if caps.has_invoke {
            Some(UiaActionPattern::Invoke)
        } else if caps.has_toggle {
            Some(UiaActionPattern::Toggle)
        } else if caps.has_selection_item {
            Some(UiaActionPattern::SelectionItem)
        } else if caps.has_expand_collapse {
            Some(UiaActionPattern::ExpandCollapse)
        } else if caps.is_focusable_edit {
            Some(UiaActionPattern::SetFocus)
        } else if caps.has_legacy_iaccessible {
            Some(UiaActionPattern::LegacyIAccessible)
        } else {
            None
        }
    }
}

/// Status of the Windows low-level hook (`WH_KEYBOARD_LL` / `WH_MOUSE_LL`) `GetMessageW` pump.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WinHookPumpStatus {
    /// `GetMessageW > 0`: normal message dispatched.
    Running,
    /// `GetMessageW == 0`: orderly `WM_QUIT` shutdown.
    Quit,
    /// `GetMessageW == -1`: fatal pump failure; hooks are lost and fail-safe stop MUST fire!
    HooksLost,
}

impl WinHookPumpStatus {
    pub const fn from_get_message_return(rc: i32) -> Self {
        if rc == -1 {
            Self::HooksLost
        } else if rc == 0 {
            Self::Quit
        } else {
            Self::Running
        }
    }

    pub const fn should_trigger_failsafe_stop(self) -> bool {
        matches!(self, Self::HooksLost)
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// 4. Privacy-Safe All-Layer Occlusion Check
// ──────────────────────────────────────────────────────────────────────────────

/// Single window entry in a front-to-back desktop Z-order stack (all layers: normal apps,
/// Dock, menu bars, notifications, floating panels, and Fabushi's own overlays).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenWindowLayer {
    pub window_id: u64,
    pub pid: u32,
    pub app_name: String,
    pub bounds: GuardRect,
    /// True when this window belongs to Fabushi AND is click-through at `(x, y)`.
    pub is_own_click_through: bool,
    /// True when this window belongs to Fabushi AND actively intercepts clicks (e.g. ConfirmPill).
    pub is_own_taking_clicks: bool,
}

/// Result of privacy-safe occlusion evaluation at a target click point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum OcclusionResult {
    /// Target window is topmost clickable layer at `(x, y)`.
    Clear,
    /// Another window covers `(x, y)` ahead of the target window.
    Blocked {
        /// Strictly generic error returned to the model (NEVER contains blocking app name).
        model_error: String,
        /// Local-only diagnostic (`"Blocked by <app>"`), suppressed (`None`) when the overlay is
        /// visible to capture so screenshots never leak foreign app names back to the model.
        local_diagnostic: Option<String>,
        blocker_pid: u32,
        blocker_window_id: u64,
    },
}

/// Canonical model-visible generic occlusion refusal message (never leaks foreign app identity).
pub const GENERIC_OCCLUSION_MODEL_ERROR: &str =
    "off_target_window: blocked by another app's window";

/// Evaluates front-to-back all-layer occlusion at `(px, py)` for `(target_pid, target_window_id)`.
pub fn evaluate_target_occlusion(
    target_pid: u32,
    target_window_id: u64,
    px: i32,
    py: i32,
    front_to_back_layers: &[ScreenWindowLayer],
    overlay_visible_to_capture: bool,
) -> OcclusionResult {
    for layer in front_to_back_layers {
        if !layer.bounds.contains_point(px, py) {
            continue;
        }
        // Skip Fabushi's own click-through overlays (e.g., hollow draw shapes, pointer halo).
        if layer.is_own_click_through && !layer.is_own_taking_clicks {
            continue;
        }
        // Reached target window cleanly without any occluding layer in front.
        if layer.pid == target_pid
            && (target_window_id == 0 || layer.window_id == target_window_id)
        {
            return OcclusionResult::Clear;
        }
        let clean_name = layer.app_name.trim();
        let local_diagnostic = if overlay_visible_to_capture {
            None
        } else if layer.is_own_taking_clicks {
            Some("Blocked by Fabushi overlay".to_string())
        } else if clean_name.is_empty() {
            Some(format!("Blocked by pid {}", layer.pid))
        } else {
            Some(format!("Blocked by {clean_name}"))
        };
        return OcclusionResult::Blocked {
            model_error: GENERIC_OCCLUSION_MODEL_ERROR.to_string(),
            local_diagnostic,
            blocker_pid: layer.pid,
            blocker_window_id: layer.window_id,
        };
    }
    OcclusionResult::Clear
}

// ──────────────────────────────────────────────────────────────────────────────
// 5. Electron / Chromium AX Typing Settle Helpers & Private-Mode Pixel Masking
// ──────────────────────────────────────────────────────────────────────────────

/// Normalizes CRLF/CR line endings and non-breaking spaces (`\u{00A0}`) before comparing
/// `AXValue` readbacks during the 200ms Electron/Chromium `axType` settle loop.
pub fn normalize_ax_text_for_compare(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\u{00A0}', " ")
}

/// Strips Electron/Chromium's lone empty-block `"\n"` / `"\r\n"` sentinel from an `AXValue`
/// string before appending or replacing content so typing does not leave a spurious blank line.
pub fn strip_electron_empty_sentinel(raw: &str) -> &str {
    match raw {
        "\n" | "\r\n" | "\r" => "",
        other => other,
    }
}

/// Returns `true` when `after` reflects `inserted` relative to `before` after CRLF & NBSP
/// normalization (eliminating double-typing in async Chromium `contenteditable` fields).
pub fn did_ax_insert_settle(before: &str, after: &str, inserted: &str) -> bool {
    let norm_ins = normalize_ax_text_for_compare(inserted);
    if norm_ins.is_empty() {
        return true;
    }
    let norm_before = normalize_ax_text_for_compare(strip_electron_empty_sentinel(before));
    let norm_after = normalize_ax_text_for_compare(strip_electron_empty_sentinel(after));
    if norm_after == norm_before {
        return false;
    }
    norm_after.contains(&norm_ins)
        && norm_after.chars().count() >= norm_before.chars().count().min(norm_ins.chars().count())
}

/// Masks every pixel in an RGBA8 buffer (`width * height * 4`) OUTSIDE `allowed_rects`
/// (`[x, y, w, h]`) to solid opaque black `[0, 0, 0, 255]` (defense-in-depth Private mode).
pub fn mask_rgba_outside_allowed_rects(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    allowed_rects: &[[i32; 4]],
) {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if rgba.len() < expected || width == 0 || height == 0 {
        return;
    }
    let rects: Vec<GuardRect> = allowed_rects
        .iter()
        .copied()
        .map(GuardRect::from_array)
        .filter(|r| !r.is_empty())
        .collect();
    for y in 0..height as i32 {
        let row_base = (y as usize) * (width as usize) * 4;
        for x in 0..width as i32 {
            let inside = rects.iter().any(|r| r.contains_point(x, y));
            if !inside {
                let idx = row_base + (x as usize) * 4;
                rgba[idx] = 0;
                rgba[idx + 1] = 0;
                rgba[idx + 2] = 0;
                rgba[idx + 3] = 255;
            }
        }
    }
}

/// Masks every pixel in an RGBA8 buffer INSIDE any `sensitive_rects` (e.g. password fields
/// or Keychain dialogs) to solid opaque black `[0, 0, 0, 255]`.
pub fn mask_rgba_sensitive_rects(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    sensitive_rects: &[[i32; 4]],
) {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if rgba.len() < expected || width == 0 || height == 0 {
        return;
    }
    for &[rx, ry, rw, rh] in sensitive_rects {
        if rw <= 0 || rh <= 0 {
            continue;
        }
        let x0 = rx.clamp(0, width as i32) as usize;
        let y0 = ry.clamp(0, height as i32) as usize;
        let x1 = rx.saturating_add(rw).clamp(0, width as i32) as usize;
        let y1 = ry.saturating_add(rh).clamp(0, height as i32) as usize;
        for y in y0..y1 {
            let row_base = y * (width as usize) * 4;
            for x in x0..x1 {
                let idx = row_base + x * 4;
                rgba[idx] = 0;
                rgba[idx + 1] = 0;
                rgba[idx + 2] = 0;
                rgba[idx + 3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composite_paint_tracker_requires_full_damage_and_resets_on_resize_or_unmap() {
        let mut tracker = CompositePaintTracker::new();
        tracker.register_window(0x100, 800, 600);
        assert!(!tracker.is_fully_painted(0x100));
        assert!(tracker.snapshot_generation(0x100).is_none());

        // Partial damage does not expose pixmap yet.
        assert!(!tracker.record_damage(0x100, GuardRect::new(0, 0, 400, 600)));
        assert!(!tracker.is_fully_painted(0x100));

        // Second damage finishes full client area coverage.
        assert!(tracker.record_damage(0x100, GuardRect::new(400, 0, 400, 600)));
        assert!(tracker.is_fully_painted(0x100));
        let gen1 = tracker.snapshot_generation(0x100).unwrap();
        assert!(tracker.keep_painted(0x100, gen1));

        // Pure move (same dimensions) preserves painted status.
        assert!(!tracker.on_configure_notify(0x100, 800, 600));
        assert!(tracker.keep_painted(0x100, gen1));

        // Resize invalidates pre-read generation so mid-read frames are discarded!
        assert!(tracker.on_configure_notify(0x100, 1024, 768));
        assert!(!tracker.is_fully_painted(0x100));
        assert!(!tracker.keep_painted(0x100, gen1));

        // Re-paint at new size, then unmap resets again.
        assert!(tracker.record_damage(0x100, GuardRect::new(0, 0, 1024, 768)));
        let gen2 = tracker.snapshot_generation(0x100).unwrap();
        assert!(gen2 > gen1);
        tracker.on_unmap_notify(0x100);
        assert!(!tracker.keep_painted(0x100, gen2));

        // MapNotify restarts clean unpainted state.
        tracker.on_map_notify(0x100, 1024, 768);
        assert!(!tracker.is_fully_painted(0x100));
    }

    #[test]
    fn atspi_password_role_and_press_whitelist_and_wayland_private_source() {
        assert!(is_atspi_password_role(ATSPI_ROLE_PASSWORD_TEXT, "mot de passe"));
        assert!(is_atspi_password_role(0, "password text"));
        assert!(!is_atspi_password_role(42, "text"));

        assert!(is_whitelisted_press_action("click"));
        assert!(is_whitelisted_press_action("Activate"));
        assert!(!is_whitelisted_press_action("show_context_menu"));

        // Never fall back to blind action 0 when only non-whitelisted actions exist!
        let risky = vec!["delete_all".to_string(), "menu".to_string()];
        assert_eq!(pick_whitelisted_atspi_action_index(&risky, "press"), None);

        let good = vec!["menu".to_string(), "Activate".to_string()];
        assert_eq!(pick_whitelisted_atspi_action_index(&good, "press"), Some(1));

        assert!(WaylandPrivateSourceCheck::validate(true, WaylandSourceType::Window).is_ok());
        assert!(WaylandPrivateSourceCheck::validate(true, WaylandSourceType::Monitor).is_err());
        assert!(WaylandPrivateSourceCheck::validate(false, WaylandSourceType::Monitor).is_ok());
    }

    #[test]
    fn windows_uwp_owner_uia_password_ladder_and_hook_pump_guards() {
        let legit_uwp = UwpWindowInfo {
            class_name: "ApplicationFrameWindow".into(),
            frame_pid: 100,
            frame_image_path: r"C:\Windows\System32\ApplicationFrameHost.exe".into(),
            core_window_pid: Some(555),
        };
        assert_eq!(resolve_uwp_window_owner(&legit_uwp), 555);

        // Class-name spoofing from non-ApplicationFrameHost binary MUST NOT re-attribute!
        let spoofed = UwpWindowInfo {
            class_name: "ApplicationFrameWindow".into(),
            frame_pid: 200,
            frame_image_path: r"C:\Temp\evil.exe".into(),
            core_window_pid: Some(555),
        };
        assert_eq!(resolve_uwp_window_owner(&spoofed), 200);

        // Fail-closed password check.
        assert!(uia_is_password_fail_closed(None));
        assert!(uia_is_password_fail_closed(Some(true)));
        assert!(!uia_is_password_fail_closed(Some(false)));

        // Pattern ladder priority: Invoke -> Toggle -> SelectionItem -> ExpandCollapse -> SetFocus -> LegacyIAccessible.
        assert_eq!(
            UiaActionPatternLadder::select_for_press(UiaElementPatternCaps {
                has_legacy_iaccessible: true,
                is_focusable_edit: true,
                ..Default::default()
            }),
            Some(UiaActionPattern::SetFocus)
        );
        assert_eq!(
            UiaActionPatternLadder::select_for_press(UiaElementPatternCaps {
                has_legacy_iaccessible: true,
                ..Default::default()
            }),
            Some(UiaActionPattern::LegacyIAccessible)
        );

        // Hook pump status.
        assert_eq!(
            WinHookPumpStatus::from_get_message_return(-1),
            WinHookPumpStatus::HooksLost
        );
        assert!(WinHookPumpStatus::HooksLost.should_trigger_failsafe_stop());
        assert!(!WinHookPumpStatus::Quit.should_trigger_failsafe_stop());
        assert!(!WinHookPumpStatus::Running.should_trigger_failsafe_stop());
    }

    #[test]
    fn occlusion_check_hides_blocker_name_from_model_and_from_visible_overlay() {
        let layers = vec![
            ScreenWindowLayer {
                window_id: 1,
                pid: 999,
                app_name: "Fabushi".into(),
                bounds: GuardRect::new(0, 0, 1000, 1000),
                is_own_click_through: true,
                is_own_taking_clicks: false,
            },
            ScreenWindowLayer {
                window_id: 2,
                pid: 200,
                app_name: "Slack".into(),
                bounds: GuardRect::new(100, 100, 300, 300),
                is_own_click_through: false,
                is_own_taking_clicks: false,
            },
            ScreenWindowLayer {
                window_id: 3,
                pid: 300,
                app_name: "Notes".into(),
                bounds: GuardRect::new(0, 0, 800, 800),
                is_own_click_through: false,
                is_own_taking_clicks: false,
            },
        ];

        // Point outside Slack hits Notes cleanly despite Fabushi click-through overlay above.
        assert_eq!(
            evaluate_target_occlusion(300, 3, 50, 50, &layers, false),
            OcclusionResult::Clear
        );

        // Point covered by Slack when overlay is NOT visible to capture: generic model error, local note has app name.
        assert_eq!(
            evaluate_target_occlusion(300, 3, 150, 150, &layers, false),
            OcclusionResult::Blocked {
                model_error: GENERIC_OCCLUSION_MODEL_ERROR.to_string(),
                local_diagnostic: Some("Blocked by Slack".to_string()),
                blocker_pid: 200,
                blocker_window_id: 2,
            }
        );

        // When overlay IS visible to capture, even local_diagnostic is suppressed so pill never leaks "Slack".
        assert_eq!(
            evaluate_target_occlusion(300, 3, 150, 150, &layers, true),
            OcclusionResult::Blocked {
                model_error: GENERIC_OCCLUSION_MODEL_ERROR.to_string(),
                local_diagnostic: None,
                blocker_pid: 200,
                blocker_window_id: 2,
            }
        );
    }

    #[test]
    fn electron_ax_type_settle_and_private_rgba_masking() {
        assert_eq!(strip_electron_empty_sentinel("\n"), "");
        assert_eq!(strip_electron_empty_sentinel("\r\n"), "");
        assert_eq!(strip_electron_empty_sentinel("hello"), "hello");
        assert!(did_ax_insert_settle("\n", "hello\u{00A0}world\r\n", "hello world"));
        assert!(!did_ax_insert_settle("abc", "abc", "xyz"));

        // 4x4 white RGBA image masked outside [1, 1, 2, 2] then sensitive rect [1, 1, 1, 1].
        let mut rgba = vec![255u8; 4 * 4 * 4];
        mask_rgba_outside_allowed_rects(&mut rgba, 4, 4, &[[1, 1, 2, 2]]);
        // Corner (0,0) is black [0,0,0,255]; interior (1,1) is still white.
        assert_eq!(&rgba[0..4], &[0, 0, 0, 255]);
        let idx_1_1 = (4 + 1) * 4;
        let idx_2_2 = (2 * 4 + 2) * 4;
        assert_eq!(&rgba[idx_1_1..idx_1_1 + 4], &[255, 255, 255, 255]);
        assert_eq!(&rgba[idx_2_2..idx_2_2 + 4], &[255, 255, 255, 255]);

        mask_rgba_sensitive_rects(&mut rgba, 4, 4, &[[1, 1, 1, 1]]);
        assert_eq!(&rgba[idx_1_1..idx_1_1 + 4], &[0, 0, 0, 255]);
        assert_eq!(&rgba[idx_2_2..idx_2_2 + 4], &[255, 255, 255, 255]);
    }
}
