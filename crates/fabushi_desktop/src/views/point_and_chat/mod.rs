//! Floating GPUI overlay and anchored frosted-glass popover windows for
//! **Fabushi Point and Chat (指向提问)**.
//!
//! Exports:
//! - [`PointAndChatSharedState`] & [`PointAndChatAction`] reactive state/action contract.
//! - [`PointOverlayView`] & [`open_point_overlay_window`] full-display transparent live-hover +
//!   drag-marquee selection overlay.
//! - [`PointPopoverView`] & [`open_point_popover_window`] anchored draggable frosted-glass Ask
//!   and Streaming Chat popover.

pub mod markdown_body;
pub mod overlay_window;
mod popover_chat_status;
mod popover_header_context;
pub mod popover_window;
pub mod shared_state;

use std::sync::Arc;

use fabushi_ui_specs::point_and_chat::{
    DisplayViewport, PointAndChatMode, ScreenRect, POPOVER_DEFAULT_WIDTH_PX, POPOVER_MAX_HEIGHT_PX,
};
use gpui::*;
use parking_lot::RwLock;

pub use overlay_window::PointOverlayView;
pub use popover_window::PointPopoverView;
pub use shared_state::{
    encoded_image_to_render_image, rgba_to_render_image, truncate_chars_with_ellipsis,
    ActiveHoverHighlight, PointAndChatAction, PointAndChatSharedState, PointAttachmentPreview,
    PointBotChoice, PointChatTurnItem, PointPendingApproval,
};

const POPOVER_MIN_WIDTH_PX: f32 = 340.0;
const POPOVER_MIN_HEIGHT_PX: f32 = 152.0;

/// Builds platform [`WindowOptions`] for a full-display transparent Point and Chat overlay window.
///
/// Always uses [`WindowKind::PopUp`] + [`WindowBounds::Windowed`] (never [`WindowBounds::Fullscreen`])
/// so macOS never triggers a native Space transition and the live desktop stays visible underneath.
pub fn build_point_overlay_window_options(
    display: DisplayViewport,
    display_id: Option<DisplayId>,
) -> WindowOptions {
    let origin = if cfg!(target_os = "macos") {
        // MacWindow::open adds screen_frame.origin + bounds.origin; keep display-local (0, 0)
        // so secondary displays are not double-offset before apply_macos_overlay_polish runs.
        point(px(0.0), px(0.0))
    } else {
        point(px(display.bounds.x), px(display.bounds.y))
    };
    let bounds = Bounds::new(
        origin,
        size(
            px(display.bounds.width.max(1.0)),
            px(display.bounds.height.max(1.0)),
        ),
    );
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some("com.fabushi.point-and-chat-overlay".to_string()),
        window_min_size: None,
        window_decorations: Some(WindowDecorations::Client),
        tabbing_identifier: None,
    }
}

/// Opens a full-display transparent selection overlay GPUI window bound to `shared`.
pub fn open_point_overlay_window(
    display: DisplayViewport,
    display_id: Option<DisplayId>,
    shared: Arc<RwLock<PointAndChatSharedState>>,
    action_tx: tokio::sync::mpsc::UnboundedSender<PointAndChatAction>,
    cx: &mut App,
) -> Result<WindowHandle<PointOverlayView>, String> {
    let options = build_point_overlay_window_options(display, display_id);
    let close_tx = action_tx.clone();
    let close_shared = Arc::clone(&shared);
    cx.open_window(options, move |window, cx| {
        #[cfg(target_os = "macos")]
        apply_macos_overlay_polish(window, display.bounds);

        window.on_window_should_close(cx, move |_win, _app| {
            let mode = close_shared.read().mode;
            if matches!(
                mode,
                PointAndChatMode::Pointing | PointAndChatMode::DragSelecting
            ) {
                let _ = close_tx.send(PointAndChatAction::CancelOverlay);
            }
            true
        });
        cx.new(|cx| PointOverlayView::new(display, shared, action_tx, cx))
    })
    .map_err(|e| format!("Failed to open Fabushi Point and Chat overlay window: {e}"))
}

fn effective_popover_bounds(bounds: ScreenRect) -> ScreenRect {
    let width = if bounds.width.is_finite() && bounds.width >= POPOVER_MIN_WIDTH_PX {
        bounds.width
    } else {
        POPOVER_DEFAULT_WIDTH_PX
    };
    let height = if bounds.height.is_finite() && bounds.height >= POPOVER_MIN_HEIGHT_PX {
        bounds.height.min(POPOVER_MAX_HEIGHT_PX)
    } else {
        220.0
    };
    ScreenRect::new(bounds.x, bounds.y, width, height)
}

/// Builds platform [`WindowOptions`] for the anchored frosted-glass Point and Chat popover window.
pub fn build_point_popover_window_options(
    bounds: ScreenRect,
    display_id: Option<DisplayId>,
) -> WindowOptions {
    let eff = effective_popover_bounds(bounds);
    let origin = if cfg!(target_os = "macos") {
        // MacWindow::open interprets origin relative to display_id; keep (0, 0) here and apply
        // exact global CoreGraphics -> AppKit frame placement in apply_macos_popover_polish.
        point(px(0.0), px(0.0))
    } else {
        point(px(eff.x), px(eff.y))
    };
    let win_bounds = Bounds::new(origin, size(px(eff.width), px(eff.height)));
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(win_bounds)),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: true,
        is_minimizable: false,
        display_id,
        window_background: WindowBackgroundAppearance::Blurred,
        app_id: Some("com.fabushi.point-and-chat-popover".to_string()),
        window_min_size: Some(size(px(POPOVER_MIN_WIDTH_PX), px(POPOVER_MIN_HEIGHT_PX))),
        window_decorations: Some(WindowDecorations::Client),
        tabbing_identifier: None,
    }
}

/// Opens the anchored frosted-glass Floating Ask & Streaming Chat popover GPUI window.
pub fn open_point_popover_window(
    bounds: ScreenRect,
    display_id: Option<DisplayId>,
    shared: Arc<RwLock<PointAndChatSharedState>>,
    action_tx: tokio::sync::mpsc::UnboundedSender<PointAndChatAction>,
    cx: &mut App,
) -> Result<WindowHandle<PointPopoverView>, String> {
    let effective_bounds = effective_popover_bounds(bounds);
    let options = build_point_popover_window_options(effective_bounds, display_id);
    let close_tx = action_tx.clone();
    cx.open_window(options, move |window, cx| {
        #[cfg(target_os = "macos")]
        apply_macos_popover_polish(window, effective_bounds, true);

        window.on_window_should_close(cx, move |_win, _app| {
            let _ = close_tx.send(PointAndChatAction::DismissPopover);
            true
        });
        cx.new(|cx| PointPopoverView::new(shared, action_tx, window, cx))
    })
    .map_err(|e| format!("Failed to open Fabushi Point and Chat popover window: {e}"))
}

#[cfg(target_os = "macos")]
fn apply_macos_overlay_polish(window: &Window, bounds: ScreenRect) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    if let RawWindowHandle::AppKit(appkit) = handle.as_raw() {
        let ns_view = appkit.ns_view.as_ptr();
        unsafe {
            crate::platform::global_hotkey::configure_macos_overlay_window(
                ns_view,
                bounds.x as f64,
                bounds.y as f64,
                bounds.width as f64,
                bounds.height as f64,
            );
        }
    }
}

#[cfg(target_os = "macos")]
fn apply_macos_popover_polish(window: &Window, bounds: ScreenRect, make_key: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    if let RawWindowHandle::AppKit(appkit) = handle.as_raw() {
        let ns_view = appkit.ns_view.as_ptr();
        unsafe {
            crate::platform::global_hotkey::configure_macos_popover_window(
                ns_view,
                bounds.x as f64,
                bounds.y as f64,
                bounds.width as f64,
                bounds.height as f64,
                make_key,
            );
        }
    }
}
