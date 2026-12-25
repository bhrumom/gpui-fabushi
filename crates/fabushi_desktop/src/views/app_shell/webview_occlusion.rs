//! Unified spatial occlusion policy and BGRA8 freeze-frame helpers for embedded native
//! `WKWebView` surfaces (right-sidebar Mini Apps, chat-bound floating Mini Apps, right-sidebar
//! Browser tabs, chat-bound floating Browser tabs, and full-screen BrowserWorkspace).
//!
//! On macOS, native `WKWebView` child views composite above GPUI's `CAMetalLayer`. Historically,
//! opening *any* popover or modal globally hid every `WKWebView` without a cached visual frame,
//! causing non-overlapping popovers (such as the bottom-left Account Popover) and centered
//! floating modals (such as Settings) to turn the right-sidebar Mini App into a solid black void.
//!
//! This module fixes both causes structurally:
//! 1. Non-dimming anchored popovers (bottom-left Account Popover, left PageRail More/Help menus)
//!    only occlude a native `WKWebView` when their window-space card rect actually intersects that
//!    surface's rect; disjoint surfaces remain **live & visible** with `popover_dismiss_passthrough`
//!    enabled so outside clicks pass through `hitTest:` to dismiss the popover cleanly.
//! 2. Full-window dimmed modals (Settings, Contacts, Calls, TaskCenter, McpTools, `ModalContainer`,
//!    Global Search, What's New, etc.) and spatially intersecting menus cleanly hide the native
//!    `WKWebView` while GPUI renders its crisp BGRA8 freeze-frame `RenderImage` underneath.

use std::sync::Arc;

use gpui::{Bounds, Pixels, RenderImage};

/// Margin (in logical pixels) expanded around anchored popover cards to account for drop shadows.
pub const POPOVER_SHADOW_MARGIN_PX: f32 = 6.0;

/// Window-space rectangle in logical pixels (top-left origin).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowRectPx {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl WindowRectPx {
    pub fn from_xywh(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width: width.max(0.0),
            height: height.max(0.0),
        }
    }

    pub fn from_bounds(bounds: Bounds<Pixels>) -> Self {
        Self::from_xywh(
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
        )
    }

    pub fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 1.0
            && self.height > 1.0
    }

    pub fn expand(&self, margin_px: f32) -> Self {
        let m = margin_px.max(0.0);
        Self {
            x: (self.x - m).max(0.0),
            y: (self.y - m).max(0.0),
            width: self.width + m * 2.0,
            height: self.height + m * 2.0,
        }
    }

    pub fn intersects(&self, other: &Self) -> bool {
        if !self.is_valid() || !other.is_valid() {
            return false;
        }
        self.x < other.x + other.width
            && self.x + self.width > other.x
            && self.y < other.y + other.height
            && self.y + self.height > other.y
    }
}

/// Evaluation outcome of active shell overlays against one specific native `WKWebView` surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NativeWebViewOcclusionDecision {
    /// True when the native `WKWebView` must be hidden so GPUI can composite a dimmed modal,
    /// opaque fullscreen overlay, or spatially intersecting popover above its freeze-frame image.
    pub visually_occluded: bool,
    /// True when a transparent-backdrop dismiss-on-outside-click popover is open elsewhere in the
    /// window without intersecting this `WKWebView`. The `WKWebView` stays live & visible while
    /// passing clicks through `hitTest:` and refusing `firstResponder` so clicking on it cleanly
    /// dismisses the popover without black-screening.
    pub popover_dismiss_passthrough: bool,
}

/// Snapshot of all active shell overlays for per-surface spatial occlusion checks.
#[derive(Debug, Clone, Default)]
pub struct ShellNativeOcclusionContext {
    /// True when any full-window dimmed backdrop or fullscreen opaque overlay is open
    /// (e.g. Settings modal, Contacts, Calls, TaskCenter, McpTools, `ModalContainer`, Global
    /// Search, Command Palette, Downloads, What's New, Usage Dialog, Passcode Lock, Media/IV/Talk
    /// overlays, BotProfile/CreateBot/Confirm/ToS modals).
    pub has_full_window_modal: bool,
    /// Exact window-space rectangles (expanded by shadow margin) of open non-dimming transparent
    /// click-to-dismiss popovers (bottom-left Account Popover, left PageRail More/Help menus).
    pub anchored_popovers: Vec<WindowRectPx>,
    /// True when a right-sidebar header dropdown (`+`, `...`, or browser page menu) is open.
    pub side_panel_dropdown_open: bool,
    /// True when the chat-column floating profile card overlay is open.
    pub chat_floating_profile_open: bool,
}

impl ShellNativeOcclusionContext {
    /// Evaluates whether a specific native `WKWebView` surface is visually occluded or should
    /// remain live with click-to-dismiss passthrough.
    pub fn evaluate_for_surface(
        &self,
        surface_rect: Option<WindowRectPx>,
        is_side_panel_docked: bool,
        is_in_chat_column: bool,
    ) -> NativeWebViewOcclusionDecision {
        if self.has_full_window_modal {
            return NativeWebViewOcclusionDecision {
                visually_occluded: true,
                popover_dismiss_passthrough: false,
            };
        }
        if is_side_panel_docked && self.side_panel_dropdown_open {
            return NativeWebViewOcclusionDecision {
                visually_occluded: true,
                popover_dismiss_passthrough: false,
            };
        }
        if is_in_chat_column && self.chat_floating_profile_open {
            return NativeWebViewOcclusionDecision {
                visually_occluded: true,
                popover_dismiss_passthrough: false,
            };
        }
        if !self.anchored_popovers.is_empty() {
            let overlaps = match surface_rect.filter(WindowRectPx::is_valid) {
                Some(rect) => self.anchored_popovers.iter().any(|p| rect.intersects(p)),
                // Fail-closed only if we truly have zero layout geometry for this surface.
                None => true,
            };
            return if overlaps {
                NativeWebViewOcclusionDecision {
                    visually_occluded: true,
                    popover_dismiss_passthrough: false,
                }
            } else {
                NativeWebViewOcclusionDecision {
                    visually_occluded: false,
                    popover_dismiss_passthrough: true,
                }
            };
        }
        NativeWebViewOcclusionDecision::default()
    }

    pub fn has_any_anchored_popover(&self) -> bool {
        !self.anchored_popovers.is_empty()
    }
}

/// Computes the conservative window-space rectangle of `#account-popover-card`.
pub fn account_popover_rect(
    vp_h: f32,
    left_px: f32,
    bottom_px: f32,
    width_px: f32,
) -> WindowRectPx {
    let safe_vp_h = if vp_h.is_finite() && vp_h > 0.0 {
        vp_h
    } else {
        800.0
    };
    let max_h = 520.0_f32.min((safe_vp_h - bottom_px).max(160.0));
    let top_y = (safe_vp_h - bottom_px - max_h).max(0.0);
    WindowRectPx::from_xywh(left_px, top_y, width_px, max_h).expand(POPOVER_SHADOW_MARGIN_PX)
}

/// Computes the conservative window-space rectangle of `#rail-more-menu-card`.
pub fn rail_more_menu_rect(vp_h: f32, more_menu_left_px: f32) -> WindowRectPx {
    let safe_vp_h = if vp_h.is_finite() && vp_h > 0.0 {
        vp_h
    } else {
        720.0
    };
    let max_h = (safe_vp_h - 62.0).max(200.0);
    WindowRectPx::from_xywh(more_menu_left_px, 46.0, 232.0, max_h).expand(POPOVER_SHADOW_MARGIN_PX)
}

/// Computes the conservative window-space rectangle of `#rail-help-menu-card`.
pub fn rail_help_menu_rect(vp_h: f32) -> WindowRectPx {
    let safe_vp_h = if vp_h.is_finite() && vp_h > 0.0 {
        vp_h
    } else {
        720.0
    };
    let card_h = 200.0_f32.min((safe_vp_h - 92.0).max(120.0));
    let top_y = (safe_vp_h - 92.0 - card_h).max(0.0);
    WindowRectPx::from_xywh(58.0, top_y, 212.0, card_h).expand(POPOVER_SHADOW_MARGIN_PX)
}

/// Converts premultiplied BGRA8 pixels (`kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little`)
/// to straight-alpha BGRA8 in-place for GPUI `RenderImage` blending, skipping opaque (`a == 255`)
/// and fully transparent (`a == 0`) pixels.
pub fn unpremultiply_bgra8_in_place(bgra: &mut [u8]) {
    for px in bgra.chunks_exact_mut(4) {
        let a = px[3];
        if a > 0 && a < 255 {
            let af = f32::from(a);
            let scale = 255.0 / af;
            px[0] = (f32::from(px[0]) * scale).round().clamp(0.0, 255.0) as u8;
            px[1] = (f32::from(px[1]) * scale).round().clamp(0.0, 255.0) as u8;
            px[2] = (f32::from(px[2]) * scale).round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// Fast sampled check confirming a BGRA8 snapshot contains at least one non-transparent pixel so
/// an unpainted/blank capture never overwrites an existing valid freeze-frame snapshot.
pub fn bgra8_has_visible_pixels(bgra: &[u8]) -> bool {
    let total_pixels = bgra.len() / 4;
    if total_pixels == 0 {
        return false;
    }
    let step = (total_pixels / 256).max(1);
    let mut idx = 0;
    while idx < total_pixels {
        if bgra[idx * 4 + 3] > 0 {
            return true;
        }
        idx += step;
    }
    false
}

/// Wraps a validated straight-alpha BGRA8 snapshot buffer directly into a GPUI [`RenderImage`]
/// with zero PNG encoding/decoding and zero R/B channel swaps.
pub fn bgra8_snapshot_to_render_image(
    width: u32,
    height: u32,
    bgra: Vec<u8>,
) -> Option<Arc<RenderImage>> {
    if width < 2 || height < 2 || width > 4096 || height > 4096 {
        return None;
    }
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if bgra.len() != expected || !bgra8_has_visible_pixels(&bgra) {
        return None;
    }
    let rgba_container = image::RgbaImage::from_raw(width, height, bgra)?;
    let frame = image::Frame::new(rgba_container);
    Some(Arc::new(RenderImage::new(vec![frame])))
}

/// Returns `true` when `snap_size` matches `bounds` aspect ratio within 4%, enabling zero-seam
/// `ObjectFit::Fill`; otherwise callers fall back to `ObjectFit::Cover` (zero black bars, zero warp).
pub fn snapshot_matches_bounds_aspect(
    snap_size: Option<(u32, u32)>,
    bounds: Option<Bounds<Pixels>>,
) -> bool {
    let (Some((sw, sh)), Some(b)) = (snap_size, bounds) else {
        return true;
    };
    let bw = f32::from(b.size.width);
    let bh = f32::from(b.size.height);
    if sw == 0 || sh == 0 || bw < 2.0 || bh < 2.0 {
        return true;
    }
    let snap_aspect = (sw as f32) / (sh as f32);
    let bounds_aspect = bw / bh;
    ((snap_aspect - bounds_aspect).abs() / bounds_aspect.max(0.01)) <= 0.04
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bottom_left_account_popover_does_not_occlude_right_sidebar_miniapp() {
        let mut ctx = ShellNativeOcclusionContext::default();
        ctx.anchored_popovers
            .push(account_popover_rect(900.0, 10.0, 58.0, 240.0));

        let right_sidebar_rect = WindowRectPx::from_xywh(920.0, 44.0, 520.0, 856.0);
        let decision = ctx.evaluate_for_surface(Some(right_sidebar_rect), true, false);
        assert!(
            !decision.visually_occluded,
            "bottom-left Account Popover must NOT hide disjoint right-sidebar MiniApp"
        );
        assert!(
            decision.popover_dismiss_passthrough,
            "disjoint right-sidebar MiniApp must pass clicks through to dismiss popover"
        );
    }

    #[test]
    fn bottom_left_account_popover_occludes_maximized_or_overlapping_webview() {
        let mut ctx = ShellNativeOcclusionContext::default();
        ctx.anchored_popovers
            .push(account_popover_rect(900.0, 10.0, 58.0, 240.0));

        // Maximized side panel starts right after the 52px PageRail -> overlaps [4, 256].
        let maximized_rect = WindowRectPx::from_xywh(52.0, 44.0, 1388.0, 856.0);
        let decision = ctx.evaluate_for_surface(Some(maximized_rect), true, false);
        assert!(decision.visually_occluded);
        assert!(!decision.popover_dismiss_passthrough);

        // Floating MiniApp dragged into the bottom-left corner -> overlaps popover.
        let overlapping_float = WindowRectPx::from_xywh(120.0, 420.0, 380.0, 420.0);
        let float_decision = ctx.evaluate_for_surface(Some(overlapping_float), false, true);
        assert!(float_decision.visually_occluded);
    }

    #[test]
    fn left_rail_more_and_help_popovers_keep_right_sidebar_live() {
        let mut ctx = ShellNativeOcclusionContext::default();
        ctx.anchored_popovers.push(rail_more_menu_rect(900.0, 58.0));
        ctx.anchored_popovers.push(rail_help_menu_rect(900.0));

        let right_sidebar = WindowRectPx::from_xywh(900.0, 44.0, 540.0, 856.0);
        let decision = ctx.evaluate_for_surface(Some(right_sidebar), true, false);
        assert!(!decision.visually_occluded);
        assert!(decision.popover_dismiss_passthrough);
    }

    #[test]
    fn settings_full_window_modal_occludes_for_freeze_frame_rendering() {
        let ctx = ShellNativeOcclusionContext {
            has_full_window_modal: true,
            ..Default::default()
        };
        let right_sidebar = WindowRectPx::from_xywh(900.0, 44.0, 540.0, 856.0);
        let decision = ctx.evaluate_for_surface(Some(right_sidebar), true, false);
        assert!(decision.visually_occluded);
        assert!(!decision.popover_dismiss_passthrough);
    }

    #[test]
    fn side_panel_dropdown_only_occludes_docked_side_panel_not_chat_floating_window() {
        let ctx = ShellNativeOcclusionContext {
            side_panel_dropdown_open: true,
            ..Default::default()
        };
        let side_rect = WindowRectPx::from_xywh(900.0, 44.0, 540.0, 856.0);
        let float_rect = WindowRectPx::from_xywh(400.0, 120.0, 420.0, 520.0);
        assert!(ctx.evaluate_for_surface(Some(side_rect), true, false).visually_occluded);
        assert!(!ctx.evaluate_for_surface(Some(float_rect), false, true).visually_occluded);
    }

    #[test]
    fn unpremultiply_bgra8_preserves_opaque_and_transparent_and_recovers_semi_alpha() {
        let mut buf = vec![
            100, 150, 200, 255, // opaque: unchanged
            0, 0, 0, 0,         // transparent: unchanged
            64, 32, 128, 128,   // ~50% premultiplied -> ~128, 64, 255
        ];
        unpremultiply_bgra8_in_place(&mut buf);
        assert_eq!(&buf[0..4], &[100, 150, 200, 255]);
        assert_eq!(&buf[4..8], &[0, 0, 0, 0]);
        assert_eq!(buf[8], 128);
        assert_eq!(buf[9], 64);
        assert_eq!(buf[10], 255);
        assert_eq!(buf[11], 128);
    }

    #[test]
    fn bgra8_snapshot_rejects_empty_or_fully_transparent_buffers_and_builds_valid_render_image() {
        let blank = vec![0u8; 4 * 4 * 4];
        assert!(bgra8_snapshot_to_render_image(4, 4, blank).is_none());
        assert!(bgra8_snapshot_to_render_image(1, 1, vec![255; 4]).is_none());

        let mut valid = vec![0u8; 4 * 4 * 4];
        valid[0..4].copy_from_slice(&[20, 40, 60, 255]);
        assert!(bgra8_snapshot_to_render_image(4, 4, valid).is_some());
    }
}
