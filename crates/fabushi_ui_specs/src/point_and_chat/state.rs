//! Deterministic state machine, global hotkey specification, semantic hover target
//! hierarchy, attached screen regions, and quick-action presets for Fabushi Point and Chat.

use serde::{Deserialize, Serialize};

use super::MAX_ATTACHED_REGIONS;
use super::geometry::{ScreenRect, should_enter_drag_select};

/// Maximum display characters for the floating source-app + snippet hover pill.
const HOVER_LABEL_MAX_CHARS: usize = 48;

pub use super::hotkey::HotkeySpec;

/// Parent container in the accessibility hierarchy for scroll-wheel / arrow expansion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HoveredAncestor {
    pub role: String,
    pub snippet: String,
    pub bounds: ScreenRect,
}

/// Semantic element currently hovered beneath the Point and Chat overlay cursor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HoveredTarget {
    pub app_name: String,
    pub process_or_bundle: String,
    pub window_title: String,
    pub browser_url: Option<String>,
    pub role: String,
    pub snippet: String,
    pub bounds: ScreenRect,
    pub window_bounds: Option<ScreenRect>,
    pub window_id: Option<u64>,
    pub display_index: usize,
    pub ancestor_chain: Vec<HoveredAncestor>,
}

/// Captured screen target metadata attached to the floating Point and Chat composer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttachedScreenRegion {
    pub id: String,
    pub app_name: String,
    pub window_title: String,
    pub browser_url: Option<String>,
    pub role: Option<String>,
    pub snippet: String,
    pub selection_rect: ScreenRect,
    pub window_bounds: Option<ScreenRect>,
    pub display_index: usize,
    pub width_px: u32,
    pub height_px: u32,
    pub ocr_text: String,
    pub ax_text: String,
    pub captured_at_ms: i64,
    pub is_marquee: bool,
}

/// Lifecycle phase of the Point and Chat overlay and floating popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PointAndChatMode {
    Idle,
    PermissionRequired,
    Pointing,
    DragSelecting,
    Capturing,
    Composing,
    Streaming,
    Error,
}

/// Layered Escape key outcome so dismissing never unexpectedly drops active work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscOutcome {
    DismissDropdown,
    CancelDrag,
    ExitPointing,
    StopStreaming,
    ClosePopover,
    Noop,
}

/// One-click starter prompt chip displayed in the empty Point and Chat composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuickActionChip {
    pub id: &'static str,
    pub label_en: &'static str,
    pub label_zh: &'static str,
    pub prompt_en: &'static str,
    pub prompt_zh: &'static str,
}

/// Built-in bilingual quick-action chips shown before the first message is sent.
pub const DEFAULT_QUICK_ACTIONS: &[QuickActionChip] = &[
    QuickActionChip {
        id: "summarize",
        label_en: "Summarize",
        label_zh: "总结要点",
        prompt_en: "Summarize what is shown here concisely.",
        prompt_zh: "请简洁总结这里展示的核心内容。",
    },
    QuickActionChip {
        id: "explain",
        label_en: "Explain",
        label_zh: "解释说明",
        prompt_en: "Explain what this means and highlight anything important.",
        prompt_zh: "请解释这里的内容，并指出需要注意的重点。",
    },
    QuickActionChip {
        id: "draft_reply",
        label_en: "Draft reply",
        label_zh: "起草回复",
        prompt_en: "Draft a clear, natural reply based on this context.",
        prompt_zh: "请根据这里的上下文帮我起草一条清晰自然的回复。",
    },
    QuickActionChip {
        id: "extract_table",
        label_en: "Extract table",
        label_zh: "提取表格",
        prompt_en: "Extract the structured data or table shown here into clean Markdown.",
        prompt_zh: "请将这里展示的数据或表格整理提取为清晰的 Markdown 表格。",
    },
];

/// Pure deterministic finite state machine driving Fabushi Point and Chat interactions.
#[derive(Debug, Clone)]
pub struct PointAndChatMachine {
    mode: PointAndChatMode,
    hovered: Option<HoveredTarget>,
    hierarchy_level: usize,
    pointer_down_origin: Option<(f32, f32)>,
    drag_rect: Option<ScreenRect>,
    attached_regions: Vec<AttachedScreenRegion>,
    pinned: bool,
    pending_approval: bool,
    error_message: Option<String>,
}

impl Default for PointAndChatMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl PointAndChatMachine {
    pub fn new() -> Self {
        Self {
            mode: PointAndChatMode::Idle,
            hovered: None,
            hierarchy_level: 0,
            pointer_down_origin: None,
            drag_rect: None,
            attached_regions: Vec::new(),
            pinned: false,
            pending_approval: false,
            error_message: None,
        }
    }

    pub fn mode(&self) -> PointAndChatMode {
        self.mode
    }

    pub fn hovered(&self) -> Option<&HoveredTarget> {
        self.hovered.as_ref()
    }

    pub fn hierarchy_level(&self) -> usize {
        self.hierarchy_level
    }

    pub fn hierarchy_depth_count(&self) -> usize {
        self.hovered
            .as_ref()
            .map(|h| 1 + h.ancestor_chain.len())
            .unwrap_or(0)
    }

    pub fn drag_rect(&self) -> Option<ScreenRect> {
        self.drag_rect
    }

    pub fn attached_regions(&self) -> &[AttachedScreenRegion] {
        &self.attached_regions
    }

    pub fn is_pinned(&self) -> bool {
        self.pinned
    }

    pub fn has_pending_approval(&self) -> bool {
        self.pending_approval
    }

    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    /// Enters live-screen pointing mode (preserving existing attached regions for `+ Add region`).
    pub fn start_pointing(&mut self) {
        self.mode = PointAndChatMode::Pointing;
        self.hovered = None;
        self.hierarchy_level = 0;
        self.pointer_down_origin = None;
        self.drag_rect = None;
        self.error_message = None;
    }

    /// Transitions to the honest permission-required state (e.g. macOS Screen Recording missing).
    pub fn set_permission_required(&mut self, message: impl Into<String>) {
        self.mode = PointAndChatMode::PermissionRequired;
        self.pointer_down_origin = None;
        self.drag_rect = None;
        self.error_message = Some(message.into());
    }

    /// Transitions to an honest structured error state.
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.mode = PointAndChatMode::Error;
        self.pointer_down_origin = None;
        self.drag_rect = None;
        self.error_message = Some(message.into());
    }

    /// Clears all attached screen regions (used when re-pointing with replace-all).
    pub fn clear_regions(&mut self) {
        self.attached_regions.clear();
    }

    /// Updates the hovered semantic target while in pointing mode.
    /// Keeps the current hierarchy expansion level if the underlying target has not changed.
    pub fn update_hover(&mut self, target: Option<HoveredTarget>) {
        if self.mode != PointAndChatMode::Pointing {
            return;
        }
        let same_target = match (&self.hovered, &target) {
            (Some(prev), Some(next)) => {
                prev.app_name == next.app_name
                    && prev.role == next.role
                    && prev.snippet == next.snippet
                    && prev.bounds == next.bounds
            }
            _ => false,
        };
        if same_target {
            if let Some(ref next) = target {
                self.hierarchy_level = self.hierarchy_level.min(next.ancestor_chain.len());
            }
        } else {
            self.hierarchy_level = 0;
        }
        self.hovered = target;
    }

    /// Steps up (`delta > 0`) or down (`delta < 0`) the hovered element's `ancestor_chain`,
    /// clamped cleanly to `0..=ancestor_chain.len()`.
    pub fn step_hierarchy(&mut self, delta: i32) -> usize {
        let max_level = self
            .hovered
            .as_ref()
            .map(|h| h.ancestor_chain.len())
            .unwrap_or(0);
        if delta > 0 {
            self.hierarchy_level = self
                .hierarchy_level
                .saturating_add(delta as usize)
                .min(max_level);
        } else if delta < 0 {
            self.hierarchy_level = self
                .hierarchy_level
                .saturating_sub(delta.unsigned_abs() as usize);
        } else {
            self.hierarchy_level = self.hierarchy_level.min(max_level);
        }
        self.hierarchy_level
    }

    /// Returns the bounding rectangle for the active hover target or selected ancestor level.
    pub fn active_hover_bounds(&self) -> Option<ScreenRect> {
        let target = self.hovered.as_ref()?;
        if self.hierarchy_level == 0 {
            Some(target.bounds)
        } else {
            target
                .ancestor_chain
                .get(self.hierarchy_level - 1)
                .map(|a| a.bounds)
                .or(Some(target.bounds))
        }
    }

    /// Returns a concise pill label (`"App · snippet"`) for the active hover target or ancestor level.
    pub fn active_hover_label(&self) -> Option<String> {
        let target = self.hovered.as_ref()?;
        let (role, snippet) = if self.hierarchy_level == 0 {
            (target.role.as_str(), target.snippet.as_str())
        } else if let Some(anc) = target.ancestor_chain.get(self.hierarchy_level - 1) {
            (anc.role.as_str(), anc.snippet.as_str())
        } else {
            (target.role.as_str(), target.snippet.as_str())
        };

        let app = target.app_name.trim();
        let detail = if !snippet.trim().is_empty() {
            snippet.trim()
        } else if !target.window_title.trim().is_empty() {
            target.window_title.trim()
        } else {
            role.trim()
        };

        let combined = match (app.is_empty(), detail.is_empty()) {
            (false, false) => format!("{app} · {detail}"),
            (false, true) => app.to_string(),
            (true, false) => detail.to_string(),
            (true, true) => "Fabushi".to_string(),
        };
        Some(truncate_chars_with_ellipsis(&combined, HOVER_LABEL_MAX_CHARS))
    }

    /// Records the pointer-down anchor when the user begins clicking or dragging in pointing mode.
    pub fn begin_pointer_down(&mut self, x: f32, y: f32) {
        if self.mode == PointAndChatMode::Pointing && x.is_finite() && y.is_finite() {
            self.pointer_down_origin = Some((x, y));
            self.drag_rect = None;
        }
    }

    /// Updates pointer position while pressed; transitions into [`PointAndChatMode::DragSelecting`]
    /// once movement reaches [`super::DRAG_THRESHOLD_PX`]. Returns `true` when drag-selecting.
    pub fn update_pointer_move(&mut self, x: f32, y: f32) -> bool {
        if !x.is_finite() || !y.is_finite() {
            return self.mode == PointAndChatMode::DragSelecting;
        }
        let Some((sx, sy)) = self.pointer_down_origin else {
            return false;
        };
        if !matches!(
            self.mode,
            PointAndChatMode::Pointing | PointAndChatMode::DragSelecting
        ) {
            return false;
        }
        if self.mode == PointAndChatMode::DragSelecting || should_enter_drag_select(sx, sy, x, y) {
            self.mode = PointAndChatMode::DragSelecting;
            self.drag_rect = Some(ScreenRect::from_two_points(sx, sy, x, y));
            true
        } else {
            false
        }
    }

    /// Completes a click or drag gesture on pointer release.
    /// Returns `Some((selected_rect, is_marquee))` and transitions to `Capturing` when a valid
    /// target rect was selected.
    pub fn finish_pointer_up(&mut self, x: f32, y: f32) -> Option<(ScreenRect, bool)> {
        let origin = self.pointer_down_origin.take();
        if self.mode == PointAndChatMode::DragSelecting {
            let rect = origin
                .map(|(sx, sy)| ScreenRect::from_two_points(sx, sy, x, y))
                .or(self.drag_rect)
                .unwrap_or_default();
            self.drag_rect = None;
            if rect.is_valid() {
                self.mode = PointAndChatMode::Capturing;
                return Some((rect, true));
            }
            self.mode = PointAndChatMode::Pointing;
            return None;
        }

        if self.mode == PointAndChatMode::Pointing {
            if let Some((sx, sy)) = origin {
                if should_enter_drag_select(sx, sy, x, y) {
                    let rect = ScreenRect::from_two_points(sx, sy, x, y);
                    self.drag_rect = None;
                    if rect.is_valid() {
                        self.mode = PointAndChatMode::Capturing;
                        return Some((rect, true));
                    }
                    return None;
                }
            }
            let rect = self.active_hover_bounds()?;
            if rect.is_valid() {
                self.mode = PointAndChatMode::Capturing;
                return Some((rect, false));
            }
        }
        None
    }

    /// Explicitly enters the capturing state (e.g. while hiding overlay & cropping pixels).
    pub fn enter_capturing(&mut self) {
        self.mode = PointAndChatMode::Capturing;
        self.pointer_down_origin = None;
        self.drag_rect = None;
    }

    /// Attaches a captured screen region (enforcing [`MAX_ATTACHED_REGIONS`]) and enters composing.
    pub fn finish_capture(&mut self, region: AttachedScreenRegion) {
        if let Some(existing) = self
            .attached_regions
            .iter_mut()
            .find(|item| item.id == region.id)
        {
            *existing = region;
        } else {
            if self.attached_regions.len() >= MAX_ATTACHED_REGIONS {
                self.attached_regions.remove(0);
            }
            self.attached_regions.push(region);
        }
        self.mode = PointAndChatMode::Composing;
        self.pointer_down_origin = None;
        self.drag_rect = None;
        self.error_message = None;
    }

    /// Removes an attached screen region by ID; returns `true` if a region was removed.
    pub fn remove_region(&mut self, id: &str) -> bool {
        let before = self.attached_regions.len();
        self.attached_regions.retain(|item| item.id != id);
        self.attached_regions.len() != before
    }

    /// Updates streaming status (`true` enters `Streaming`; `false` returns to `Composing`).
    pub fn set_streaming(&mut self, streaming: bool) {
        if streaming {
            self.mode = PointAndChatMode::Streaming;
            self.error_message = None;
        } else if self.mode == PointAndChatMode::Streaming {
            self.mode = PointAndChatMode::Composing;
        }
    }

    /// Toggles always-on-top pin state and returns the new pinned value.
    pub fn toggle_pin(&mut self) -> bool {
        self.pinned = !self.pinned;
        self.pinned
    }

    /// Updates whether an inline tool approval card is currently awaiting user decision.
    pub fn set_pending_approval(&mut self, pending: bool) {
        self.pending_approval = pending;
    }

    /// Resets the state machine back to `Idle`.
    pub fn reset(&mut self) {
        self.mode = PointAndChatMode::Idle;
        self.hovered = None;
        self.hierarchy_level = 0;
        self.pointer_down_origin = None;
        self.drag_rect = None;
        self.attached_regions.clear();
        self.pinned = false;
        self.pending_approval = false;
        self.error_message = None;
    }

    /// Handles layered Escape dismissal:
    /// dropdown -> active drag -> pointing overlay -> active stream -> popover -> noop.
    pub fn handle_escape(&mut self, dropdown_open: bool) -> EscOutcome {
        if dropdown_open {
            return EscOutcome::DismissDropdown;
        }
        match self.mode {
            PointAndChatMode::DragSelecting => {
                self.pointer_down_origin = None;
                self.drag_rect = None;
                self.mode = PointAndChatMode::Pointing;
                EscOutcome::CancelDrag
            }
            PointAndChatMode::Pointing => {
                self.pointer_down_origin = None;
                self.drag_rect = None;
                self.hovered = None;
                self.hierarchy_level = 0;
                self.mode = if self.attached_regions.is_empty() {
                    PointAndChatMode::Idle
                } else {
                    PointAndChatMode::Composing
                };
                EscOutcome::ExitPointing
            }
            PointAndChatMode::Streaming => {
                self.mode = PointAndChatMode::Composing;
                EscOutcome::StopStreaming
            }
            PointAndChatMode::Composing
            | PointAndChatMode::PermissionRequired
            | PointAndChatMode::Error
            | PointAndChatMode::Capturing => {
                self.mode = PointAndChatMode::Idle;
                self.pinned = false;
                self.pending_approval = false;
                self.error_message = None;
                EscOutcome::ClosePopover
            }
            PointAndChatMode::Idle => EscOutcome::Noop,
        }
    }

    /// Returns `true` only when clicking outside the floating popover should auto-dismiss it.
    /// Always returns `false` while pinned, streaming, capturing, pointing, awaiting tool approval,
    /// or when the user has unsent text in the composer.
    pub fn should_auto_dismiss_on_outside_click(&self, has_unsent_text: bool) -> bool {
        if self.pinned || self.pending_approval || has_unsent_text {
            return false;
        }
        matches!(
            self.mode,
            PointAndChatMode::Composing
                | PointAndChatMode::PermissionRequired
                | PointAndChatMode::Error
        )
    }
}

fn truncate_chars_with_ellipsis(input: &str, max_chars: usize) -> String {
    let normalized = input.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = normalized.chars().count();
    if count <= max_chars || max_chars == 0 {
        return normalized;
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = normalized.chars().take(keep).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_target() -> HoveredTarget {
        HoveredTarget {
            app_name: "Calendar".to_string(),
            process_or_bundle: "com.apple.iCal".to_string(),
            window_title: "December 2026".to_string(),
            browser_url: None,
            role: "AXGroup".to_string(),
            snippet: "Launch review".to_string(),
            bounds: ScreenRect::new(100.0, 200.0, 180.0, 48.0),
            window_bounds: Some(ScreenRect::new(40.0, 40.0, 1100.0, 760.0)),
            window_id: Some(42),
            display_index: 0,
            ancestor_chain: vec![
                HoveredAncestor {
                    role: "AXColumn".to_string(),
                    snippet: "Friday Dec 12".to_string(),
                    bounds: ScreenRect::new(90.0, 100.0, 200.0, 600.0),
                },
                HoveredAncestor {
                    role: "AXGrid".to_string(),
                    snippet: "Week view".to_string(),
                    bounds: ScreenRect::new(50.0, 80.0, 1000.0, 680.0),
                },
            ],
        }
    }

    fn sample_region(id: &str) -> AttachedScreenRegion {
        AttachedScreenRegion {
            id: id.to_string(),
            app_name: "Calendar".to_string(),
            window_title: "December 2026".to_string(),
            browser_url: None,
            role: Some("AXGroup".to_string()),
            snippet: "Launch review".to_string(),
            selection_rect: ScreenRect::new(100.0, 200.0, 180.0, 48.0),
            window_bounds: Some(ScreenRect::new(40.0, 40.0, 1100.0, 760.0)),
            display_index: 0,
            width_px: 360,
            height_px: 96,
            ocr_text: "Launch review 10:00 AM".to_string(),
            ax_text: "Launch review".to_string(),
            captured_at_ms: 1_765_519_000_000,
            is_marquee: false,
        }
    }

    #[test]
    fn machine_hierarchy_click_drag_escape_and_auto_dismiss_guards() {
        let mut m = PointAndChatMachine::new();
        assert_eq!(m.mode(), PointAndChatMode::Idle);
        assert_eq!(m.handle_escape(false), EscOutcome::Noop);

        m.start_pointing();
        m.update_hover(Some(sample_target()));
        assert_eq!(
            m.active_hover_bounds(),
            Some(ScreenRect::new(100.0, 200.0, 180.0, 48.0))
        );
        assert_eq!(
            m.active_hover_label().as_deref(),
            Some("Calendar · Launch review")
        );

        assert_eq!(m.step_hierarchy(1), 1);
        assert_eq!(
            m.active_hover_bounds(),
            Some(ScreenRect::new(90.0, 100.0, 200.0, 600.0))
        );
        assert_eq!(m.step_hierarchy(10), 2);
        assert_eq!(m.step_hierarchy(-5), 0);

        // Drag >= 6px enters DragSelecting, Esc cancels drag back to Pointing
        m.begin_pointer_down(100.0, 100.0);
        assert!(!m.update_pointer_move(102.0, 103.0));
        assert!(m.update_pointer_move(140.0, 150.0));
        assert_eq!(m.mode(), PointAndChatMode::DragSelecting);
        assert_eq!(m.handle_escape(false), EscOutcome::CancelDrag);
        assert_eq!(m.mode(), PointAndChatMode::Pointing);

        // Single click locks hovered element
        m.begin_pointer_down(120.0, 220.0);
        let picked = m.finish_pointer_up(121.0, 221.0);
        assert_eq!(
            picked,
            Some((ScreenRect::new(100.0, 200.0, 180.0, 48.0), false))
        );
        assert_eq!(m.mode(), PointAndChatMode::Capturing);

        // Attach regions up to MAX_ATTACHED_REGIONS (4)
        for i in 0..5 {
            m.finish_capture(sample_region(&format!("r{i}")));
        }
        assert_eq!(m.attached_regions().len(), MAX_ATTACHED_REGIONS);
        assert_eq!(m.attached_regions()[0].id, "r1");
        assert_eq!(m.mode(), PointAndChatMode::Composing);

        // Auto-dismiss guards
        assert!(m.should_auto_dismiss_on_outside_click(false));
        assert!(!m.should_auto_dismiss_on_outside_click(true));
        assert!(m.toggle_pin());
        assert!(!m.should_auto_dismiss_on_outside_click(false));
        assert!(!m.toggle_pin());
        m.set_pending_approval(true);
        assert!(!m.should_auto_dismiss_on_outside_click(false));
        m.set_pending_approval(false);
        m.set_streaming(true);
        assert!(!m.should_auto_dismiss_on_outside_click(false));

        // Layered Escape
        assert_eq!(m.handle_escape(true), EscOutcome::DismissDropdown);
        assert_eq!(m.mode(), PointAndChatMode::Streaming);
        assert_eq!(m.handle_escape(false), EscOutcome::StopStreaming);
        assert_eq!(m.mode(), PointAndChatMode::Composing);
        assert_eq!(m.handle_escape(false), EscOutcome::ClosePopover);
        assert_eq!(m.mode(), PointAndChatMode::Idle);

        assert_eq!(DEFAULT_QUICK_ACTIONS.len(), 4);
    }
}
