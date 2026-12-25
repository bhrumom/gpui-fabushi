//! Shared reactive state, action channel enum, display view-models, and BGRA8
//! `RenderImage` conversion helpers for **Fabushi Point and Chat (指向提问)**.
//!
//! Mirrors the proven `Arc<RwLock<SharedState>>` + `tokio::sync::mpsc::UnboundedSender`
//! architecture used by detached floating desktop windows, augmented with an event-driven
//! `tokio::sync::Notify` wakeup so overlay hover highlights and streaming Bot tokens
//! repaint immediately with zero polling.

use std::sync::Arc;

use fabushi_ui_specs::point_and_chat::{
    AttachedScreenRegion, HoveredTarget, PointAndChatMode, ScreenRect,
};
use gpui::RenderImage;

use crate::theme::palette::TdesktopThemePalette;

const MAX_RENDER_IMAGE_DIMENSION: u32 = 4096;
const MAX_RENDER_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// Actions emitted from [`super::overlay_window::PointOverlayView`] and
/// [`super::popover_window::PointPopoverView`] back to `AppShell`.
#[derive(Debug, Clone, PartialEq)]
pub enum PointAndChatAction {
    HoverMoved {
        display_index: usize,
        screen_x: f32,
        screen_y: f32,
    },
    HierarchyStep {
        delta: i32,
    },
    SelectClick {
        display_index: usize,
        screen_x: f32,
        screen_y: f32,
    },
    SelectMarquee {
        display_index: usize,
        rect: ScreenRect,
    },
    CancelOverlay,
    SubmitPrompt {
        prompt: String,
        bot_user_id: Option<i64>,
    },
    StopStreaming,
    SelectBot {
        bot_user_id: i64,
    },
    AddOrRepointRegion {
        replace_all: bool,
    },
    RemoveRegion {
        region_id: String,
    },
    TogglePin,
    OpenInFabushi,
    ResolveApproval {
        approval_id: String,
        approved: bool,
    },
    OpenPermissionSettings {
        screen_recording: bool,
    },
    RetryPermissions,
    OpenProviderSettings,
    DismissPopover,
}

/// Selectable Fabushi Bot entry shown in the floating popover's Bot Selector pill & dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointBotChoice {
    pub user_id: i64,
    pub username: String,
    pub display_name: String,
    pub subtitle: String,
    pub accent_hex: u32,
    pub is_default: bool,
}

impl PointBotChoice {
    /// Returns a crisp uppercase initial character for compact Bot avatar badges.
    pub fn avatar_initial(&self) -> String {
        self.display_name
            .trim()
            .chars()
            .next()
            .or_else(|| self.username.trim().chars().next())
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "F".to_string())
    }
}

/// Captured screen region metadata paired with optional decoded GPUI thumbnails & zoom previews.
#[derive(Clone)]
pub struct PointAttachmentPreview {
    pub region: AttachedScreenRegion,
    pub thumbnail: Option<Arc<RenderImage>>,
    pub full_preview: Option<Arc<RenderImage>>,
}

/// Single user or Bot message turn displayed inside the floating streaming chat area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointChatTurnItem {
    pub id: String,
    pub is_user: bool,
    pub text: String,
    pub attachment_labels: Vec<String>,
    pub is_streaming: bool,
    pub timestamp_label: String,
}

/// Inline tool approval prompt surfaced when a Bot requests a gated action during a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointPendingApproval {
    pub approval_id: String,
    pub tool_name: String,
    pub summary: String,
    pub risk_level: String,
}

/// Resolved hover highlight geometry and label after applying the user's hierarchy step depth.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveHoverHighlight {
    pub display_index: usize,
    pub bounds: ScreenRect,
    pub app_name: String,
    pub snippet: String,
    pub level_1based: usize,
    pub total_levels: usize,
}

/// Thread-safe live state synchronized between `AppShell`, the transparent selection overlay,
/// and the anchored frosted-glass floating Ask & Streaming Chat popover window.
#[derive(Clone)]
pub struct PointAndChatSharedState {
    pub mode: PointAndChatMode,
    /// Monotonic revision counter incremented by [`Self::notify_changed`] on every state update.
    pub version: u64,
    /// Event-driven notifier woken by [`Self::notify_changed`] so floating views repaint reactively.
    pub wake_notify: Arc<tokio::sync::Notify>,
    /// Live semantic hover target under the pointer during overlay Pointing mode.
    pub hovered: Option<HoveredTarget>,
    /// Active ancestor step depth (`0` = leaf target, `1..=ancestor_chain.len()` = expanded container).
    pub hierarchy_depth: usize,
    /// Captured screen regions attached to the current floating Ask session (up to 4).
    pub attachments: Vec<PointAttachmentPreview>,
    /// Available Fabushi Bots selectable from the popover header pill.
    pub available_bots: Vec<PointBotChoice>,
    /// Currently targeted Fabushi Bot `user_id` (`None` falls back to default / first available Bot).
    pub selected_bot_user_id: Option<i64>,
    /// Mirrored conversation turns for the floating chat stream.
    pub turns: Vec<PointChatTurnItem>,
    /// Live progress status line shown while streaming or executing tools.
    pub active_progress_label: Option<String>,
    /// Active inline tool approval card requiring user sign-off (`Approve Once` / `Deny`).
    pub pending_approval: Option<PointPendingApproval>,
    /// Whether the popover is pinned on top (disables outside-click auto-dismiss).
    pub pinned: bool,
    /// Whether OS screen capture permission is granted (checked honestly on macOS; `true` elsewhere).
    pub screen_recording_granted: bool,
    /// Whether OS Accessibility hover hit-testing permission is granted.
    pub accessibility_granted: bool,
    /// Honest error message displayed when `mode == PointAndChatMode::Error`.
    pub error_message: Option<String>,
    /// When `true` alongside an error, surfaces a direct `Open Provider Settings` action button.
    pub error_needs_provider_settings: bool,
    /// Formatted global hotkey label (e.g. `⌥Space` or `Alt+Shift+Space`) for subtle shortcut hints.
    pub hotkey_label: String,
    /// Active UI language (`true` => `zh-CN`, `false` => `en`).
    pub is_zh: bool,
    /// Live Fabushi desktop theme palette (`Light` / `Dark`).
    pub palette: TdesktopThemePalette,
}

impl PointAndChatSharedState {
    /// Creates an idle shared state configured with the active theme, language, and shortcut hint.
    pub fn new(
        is_zh: bool,
        palette: TdesktopThemePalette,
        hotkey_label: impl Into<String>,
    ) -> Self {
        Self {
            mode: PointAndChatMode::Idle,
            version: 0,
            wake_notify: Arc::new(tokio::sync::Notify::new()),
            hovered: None,
            hierarchy_depth: 0,
            attachments: Vec::new(),
            available_bots: Vec::new(),
            selected_bot_user_id: None,
            turns: Vec::new(),
            active_progress_label: None,
            pending_approval: None,
            pinned: false,
            screen_recording_granted: true,
            accessibility_granted: true,
            error_message: None,
            error_needs_provider_settings: false,
            hotkey_label: hotkey_label.into(),
            is_zh,
            palette,
        }
    }

    /// Bumps the state revision counter and wakes all waiting overlay/popover GPUI views.
    pub fn notify_changed(&mut self) {
        self.version = self.version.wrapping_add(1);
        self.wake_notify.notify_waiters();
    }

    /// Returns the currently targeted Fabushi Bot choice, falling back to default or first entry.
    pub fn selected_bot(&self) -> Option<&PointBotChoice> {
        if let Some(id) = self.selected_bot_user_id {
            if let Some(found) = self.available_bots.iter().find(|b| b.user_id == id) {
                return Some(found);
            }
        }
        self.available_bots
            .iter()
            .find(|b| b.is_default)
            .or_else(|| self.available_bots.first())
    }

    /// Returns `true` while a streaming Bot reply is actively in flight.
    pub fn is_streaming(&self) -> bool {
        self.mode == PointAndChatMode::Streaming || self.turns.iter().any(|t| t.is_streaming)
    }

    /// Returns `true` only when losing window focus should auto-dismiss the floating popover.
    ///
    /// Never auto-dismisses when pinned, streaming, awaiting tool approval, displaying a
    /// permission prompt, capturing, or while the user has unsent input text.
    pub fn can_auto_dismiss_on_blur(&self, has_unsent_text: bool) -> bool {
        if self.pinned
            || self.is_streaming()
            || self.pending_approval.is_some()
            || has_unsent_text
        {
            return false;
        }
        !matches!(
            self.mode,
            PointAndChatMode::PermissionRequired
                | PointAndChatMode::Capturing
                | PointAndChatMode::Pointing
                | PointAndChatMode::DragSelecting
        )
    }

    /// Resolves the active hover highlight rectangle, source app name, snippet, and hierarchy level.
    pub fn active_hover_highlight(&self) -> Option<ActiveHoverHighlight> {
        let target = self.hovered.as_ref()?;
        let total_levels = 1 + target.ancestor_chain.len();
        let depth = self.hierarchy_depth.min(target.ancestor_chain.len());

        let (bounds, raw_snippet) = if depth == 0 {
            let text = if !target.snippet.trim().is_empty() {
                target.snippet.trim()
            } else if !target.window_title.trim().is_empty() {
                target.window_title.trim()
            } else {
                target.role.trim()
            };
            (target.bounds, text)
        } else {
            let ancestor = &target.ancestor_chain[depth - 1];
            let text = if !ancestor.snippet.trim().is_empty() {
                ancestor.snippet.trim()
            } else if !ancestor.role.trim().is_empty() {
                ancestor.role.trim()
            } else {
                target.window_title.trim()
            };
            (ancestor.bounds, text)
        };

        if !bounds.is_valid() {
            return None;
        }

        let app_name = if !target.app_name.trim().is_empty() {
            target.app_name.trim().to_string()
        } else if !target.process_or_bundle.trim().is_empty() {
            target.process_or_bundle.trim().to_string()
        } else {
            "Window".to_string()
        };

        Some(ActiveHoverHighlight {
            display_index: target.display_index,
            bounds,
            app_name,
            snippet: truncate_chars_with_ellipsis(raw_snippet, 38),
            level_1based: depth + 1,
            total_levels,
        })
    }
}

/// Converts packed RGBA8 pixel bytes into a BGRA8 GPUI [`RenderImage`] (`px.swap(0, 2)`).
///
/// GPUI's GPU image upload expects BGRA8 byte ordering (`R` and `B` channels swapped relative to
/// standard RGBA8 buffers produced by screen capture and image decoders).
pub fn rgba_to_render_image(rgba: &[u8], width: u32, height: u32) -> Option<Arc<RenderImage>> {
    if width == 0
        || height == 0
        || width > MAX_RENDER_IMAGE_DIMENSION
        || height > MAX_RENDER_IMAGE_DIMENSION
    {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if expected > MAX_RENDER_IMAGE_BYTES || rgba.len() != expected {
        return None;
    }
    let mut img_buf = image::RgbaImage::from_raw(width, height, rgba.to_vec())?;
    for px in img_buf.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(img_buf)])))
}

/// Decodes encoded PNG/JPEG/WebP image bytes into a BGRA8 GPUI [`RenderImage`] for zoom previews.
pub fn encoded_image_to_render_image(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    if bytes.is_empty() || bytes.len() > MAX_RENDER_IMAGE_BYTES {
        return None;
    }
    let decoded = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = decoded.dimensions();
    rgba_to_render_image(decoded.as_raw(), w, h)
}

/// Truncates a UTF-8 label to at most `max_chars` scalar characters, collapsing internal newlines
/// and appending `…` when truncated.
pub fn truncate_chars_with_ellipsis(raw: &str, max_chars: usize) -> String {
    let cleaned = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if max_chars == 0 || cleaned.is_empty() {
        return String::new();
    }
    let mut chars = cleaned.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabushi_ui_specs::point_and_chat::HoveredAncestor;

    #[test]
    fn rgba_to_render_image_validates_dimensions_and_converts_bgra() {
        assert!(rgba_to_render_image(&[], 0, 10).is_none());
        assert!(rgba_to_render_image(&[0u8; 4], 2, 2).is_none());
        // 1x1 red pixel in RGBA8 -> succeeds and returns RenderImage
        let rgba = [255u8, 16, 32, 255];
        let img = rgba_to_render_image(&rgba, 1, 1);
        assert!(img.is_some());
    }

    #[test]
    fn active_hover_highlight_steps_through_ancestor_chain() {
        let mut state = PointAndChatSharedState::new(false, TdesktopThemePalette::default(), "⌥Space");
        state.hovered = Some(HoveredTarget {
            app_name: "Calendar".to_string(),
            process_or_bundle: "com.apple.iCal".to_string(),
            window_title: "December 2026".to_string(),
            browser_url: None,
            role: "AXButton".to_string(),
            snippet: "Launch review".to_string(),
            bounds: ScreenRect {
                x: 100.0,
                y: 200.0,
                width: 180.0,
                height: 44.0,
            },
            window_bounds: None,
            window_id: Some(42),
            display_index: 0,
            ancestor_chain: vec![HoveredAncestor {
                role: "AXGroup".to_string(),
                snippet: "Friday, Dec 12".to_string(),
                bounds: ScreenRect {
                    x: 80.0,
                    y: 120.0,
                    width: 240.0,
                    height: 500.0,
                },
            }],
        });

        let leaf = state.active_hover_highlight().expect("leaf highlight");
        assert_eq!(leaf.app_name, "Calendar");
        assert_eq!(leaf.snippet, "Launch review");
        assert_eq!(leaf.level_1based, 1);
        assert_eq!(leaf.total_levels, 2);

        state.hierarchy_depth = 5; // clamped to ancestor_chain.len() == 1
        let parent = state.active_hover_highlight().expect("parent highlight");
        assert_eq!(parent.snippet, "Friday, Dec 12");
        assert_eq!(parent.level_1based, 2);
        assert_eq!(parent.total_levels, 2);
        assert_eq!(parent.bounds.height, 500.0);
    }

    #[test]
    fn blur_auto_dismiss_guards_pinned_streaming_approval_and_draft_text() {
        let mut state = PointAndChatSharedState::new(false, TdesktopThemePalette::default(), "⌥Space");
        state.mode = PointAndChatMode::Composing;
        assert!(state.can_auto_dismiss_on_blur(false));
        assert!(!state.can_auto_dismiss_on_blur(true));

        state.pinned = true;
        assert!(!state.can_auto_dismiss_on_blur(false));
        state.pinned = false;

        state.mode = PointAndChatMode::Streaming;
        assert!(!state.can_auto_dismiss_on_blur(false));
        state.mode = PointAndChatMode::Composing;

        state.pending_approval = Some(PointPendingApproval {
            approval_id: "apr-1".to_string(),
            tool_name: "calendar_create".to_string(),
            summary: "Create Dinner booking".to_string(),
            risk_level: "medium".to_string(),
        });
        assert!(!state.can_auto_dismiss_on_blur(false));
    }

    #[test]
    fn selected_bot_resolves_explicit_default_and_fallback() {
        let mut state = PointAndChatSharedState::new(false, TdesktopThemePalette::default(), "⌥Space");
        state.available_bots = vec![
            PointBotChoice {
                user_id: 10,
                username: "chief".to_string(),
                display_name: "Chief".to_string(),
                subtitle: "Ops".to_string(),
                accent_hex: 0x0A84FF,
                is_default: false,
            },
            PointBotChoice {
                user_id: 20,
                username: "fabushi_bot".to_string(),
                display_name: "Fabushi".to_string(),
                subtitle: "Assistant".to_string(),
                accent_hex: 0x10B981,
                is_default: true,
            },
        ];
        assert_eq!(state.selected_bot().map(|b| b.user_id), Some(20));
        state.selected_bot_user_id = Some(10);
        assert_eq!(state.selected_bot().map(|b| b.user_id), Some(10));
    }
}
