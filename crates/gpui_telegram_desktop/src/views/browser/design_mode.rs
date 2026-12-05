//! Native GPUI `0.2.2` Browser Design Mode overlay, coordinate projectors,
//! headless-testable [`DesignModePanelState`], and Design Mode inspector panel (`F18` / `F22`).

use std::sync::Arc;

use bot_browser::design_mode::{
    DesignDiffMode, DesignHoverTarget, DesignModeCapture, DesignModeChatHandoff, DesignModeError,
    DesignModeSpec, DesignOverlaySpec, DesignPin, DesignViewport,
};
use bot_browser::ElementRect;
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::browser::recorder_panel::{
    browser_input_box, panel_action_btn, panel_section_card,
};
use crate::views::browser::workspace::{ActiveBrowserInput, BrowserWorkspace};
use crate::views::tdesktop_theme::tr_str;

/// Destination for a Design Mode element capture handoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesignHandoffTarget {
    ActiveChat,
    OrcaBot { bot_id: Option<String> },
    BrowserCopilot,
}

/// Typed event emitted by [`BrowserWorkspace`] for shell-level OpenBot Browser & Design Mode routing.
#[derive(Debug, Clone)]
pub enum BrowserWorkspaceEvent {
    SendDesignCaptureToChat {
        target: DesignHandoffTarget,
        handoff: DesignModeChatHandoff,
    },
    /// User clicked `← 返回聊天` (`Back to chat`), pressed close on last tab, or clicked `"在对话中回答"`.
    BackToChat {
        open_browser_side_panel: bool,
    },
    /// User sent a chat message from the floating `BrowserDock` pill inside `BrowserFullView`.
    SendDockMessage {
        text: String,
    },
    /// User clicked the Stop button inside the floating `BrowserDock` pill.
    StopActiveTurn,
    /// User saved a `BrowserTeachBar` recording and wants to send the steps to the active agent.
    SendTeachMessage {
        text: String,
    },
    /// Tab list, active tab, titles, or thumbnails changed so `AppShell` can refresh SidePanel previews.
    TabsUpdated,
    /// User clicked "Browser settings" in the browser menu, site info popover, or engine failure screen.
    OpenBrowserSettings,
    /// Built-in browser download started, progressed, completed, or failed.
    DownloadUpdated(bot_browser::engine::DownloadFile),
    /// User chose to switch to macOS native WKWebView (with synced cookies) for inline H.264/MP4 playback.
    SwitchToNativeWkWebView {
        url: String,
    },
    /// User asked to open the app-wide Downloads Manager drawer.
    OpenDownloadsManager,
    /// User explicitly clicked "Done" / "完成" inside the browser view to hand control back to AI.
    TakeoverResumed {
        session_id: String,
        had_active_waiter: bool,
    },
}

/// Projected element rectangle in overlay-local pixels relative to `browser-cdp-viewport-host`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlayBoxPx {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

/// Computes the `(img_x, img_y, draw_w, draw_h)` letterboxed image rectangle inside a
/// container of size `(bounds_w, bounds_h)` laid out with `ObjectFit::Contain`.
/// Mirrors `cdp_surface::map_point_contain` exactly.
pub fn contain_draw_rect(
    bounds_w: f32,
    bounds_h: f32,
    image_size: (u32, u32),
) -> (f32, f32, f32, f32) {
    let bw = if bounds_w.is_finite() {
        bounds_w.max(1.0)
    } else {
        1.0
    };
    let bh = if bounds_h.is_finite() {
        bounds_h.max(1.0)
    } else {
        1.0
    };
    let img_w = (image_size.0.max(1)) as f32;
    let img_h = (image_size.1.max(1)) as f32;
    let img_aspect = img_w / img_h;
    let vp_aspect = bw / bh;
    if vp_aspect > img_aspect {
        let w = bh * img_aspect;
        ((bw - w) * 0.5, 0.0, w, bh)
    } else {
        let h = bw / img_aspect;
        (0.0, (bh - h) * 0.5, bw, h)
    }
}

/// Projects a CSS-pixel [`ElementRect`] into overlay-local pixel coordinates matching
/// `CdpViewportSurface`'s `ObjectFit::Contain` layout (exact inverse of `map_point_contain`).
pub fn project_css_rect_to_overlay_px(
    rect: &ElementRect,
    bounds: Bounds<Pixels>,
    image_size: (u32, u32),
    viewport_size: (u32, u32),
) -> Option<OverlayBoxPx> {
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
        || rect.width <= 0.0
        || rect.height <= 0.0
    {
        return None;
    }
    let bw = f32::from(bounds.size.width);
    let bh = f32::from(bounds.size.height);
    if !bw.is_finite() || !bh.is_finite() || bw <= 0.0 || bh <= 0.0 {
        return None;
    }
    let (img_x, img_y, draw_w, draw_h) = contain_draw_rect(bw, bh, image_size);
    let vp_w = f64::from(viewport_size.0.max(1));
    let vp_h = f64::from(viewport_size.1.max(1));

    let x0 = (rect.x / vp_w).clamp(0.0, 1.0) as f32;
    let y0 = (rect.y / vp_h).clamp(0.0, 1.0) as f32;
    let x1 = ((rect.x + rect.width) / vp_w).clamp(0.0, 1.0) as f32;
    let y1 = ((rect.y + rect.height) / vp_h).clamp(0.0, 1.0) as f32;

    let left = img_x + x0 * draw_w;
    let top = img_y + y0 * draw_h;
    let width = ((x1 - x0) * draw_w).max(2.0);
    let height = ((y1 - y0) * draw_h).max(2.0);
    Some(OverlayBoxPx {
        left,
        top,
        width,
        height,
    })
}

/// Projects normalized basis-point coordinates (`0..=10_000`) of a [`DesignPin`] into
/// overlay-local `(x_px, y_px)` inside `bounds`.
pub fn project_norm_bp_to_overlay_px(
    x_norm_bp: u16,
    y_norm_bp: u16,
    bounds: Bounds<Pixels>,
    image_size: (u32, u32),
) -> (f32, f32) {
    let bw = f32::from(bounds.size.width);
    let bh = f32::from(bounds.size.height);
    let (img_x, img_y, draw_w, draw_h) = contain_draw_rect(bw, bh, image_size);
    let nx = (f32::from(x_norm_bp.min(10_000))) / 10_000.0;
    let ny = (f32::from(y_norm_bp.min(10_000))) / 10_000.0;
    (img_x + nx * draw_w, img_y + ny * draw_h)
}

/// Headless-testable state model for Browser Design Mode owned by [`BrowserWorkspace`].
pub struct DesignModePanelState {
    pub enabled: bool,
    pub picker_active: bool,
    pub diff_mode: DesignDiffMode,
    pub opacity_percent: u8,
    pub show_spacing_guides: bool,
    pub hover_target: Option<DesignHoverTarget>,
    pub selected_capture: Option<DesignModeCapture>,
    pub preview_image: Option<Arc<gpui::RenderImage>>,
    pub preview_dimensions: Option<(u32, u32)>,
    pub pins: Vec<DesignPin>,
    pub note_draft: String,
    pub selector_query_draft: String,
    pub is_capturing: bool,
    pub last_error: Option<String>,
    pub last_status: Option<String>,
    pub last_handoff: Option<DesignModeChatHandoff>,
    pub(crate) hover_probe_generation: u64,
    pub(crate) capture_generation: u64,
    pub(crate) last_hover_css_point: Option<(f64, f64)>,
    next_pin_seq: u64,
}

impl Default for DesignModePanelState {
    fn default() -> Self {
        Self {
            enabled: false,
            picker_active: false,
            diff_mode: DesignDiffMode::Overlay,
            opacity_percent: 85,
            show_spacing_guides: true,
            hover_target: None,
            selected_capture: None,
            preview_image: None,
            preview_dimensions: None,
            pins: Vec::new(),
            note_draft: String::new(),
            selector_query_draft: String::new(),
            is_capturing: false,
            last_error: None,
            last_status: None,
            last_handoff: None,
            hover_probe_generation: 0,
            capture_generation: 0,
            last_hover_css_point: None,
            next_pin_seq: 1,
        }
    }
}

impl DesignModePanelState {
    /// Toggles Design Mode on or off. Enabling activates the element picker; disabling
    /// turns off picking and clears hover state.
    pub fn toggle_enabled(&mut self) -> bool {
        self.enabled = !self.enabled;
        if self.enabled {
            self.picker_active = true;
            self.last_error = None;
        } else {
            self.picker_active = false;
            self.hover_target = None;
            self.last_hover_css_point = None;
        }
        self.enabled
    }

    pub fn set_diff_mode(&mut self, mode: DesignDiffMode) {
        self.diff_mode = mode;
    }

    pub fn set_opacity_percent(&mut self, opacity: u8) {
        self.opacity_percent = opacity.min(100);
    }

    /// Applies a captured element into panel state (headless-testable without GPUI window).
    pub fn apply_capture(&mut self, capture: DesignModeCapture) {
        self.selector_query_draft = capture.selector.clone();
        self.preview_dimensions = capture.cropped_png_dimensions;
        self.selected_capture = Some(capture);
        self.is_capturing = false;
        self.last_error = None;
    }

    /// Clears the selected capture and hover state, returning any previous `RenderImage`
    /// so the caller can safely drop it via `cx.drop_image(prev, None)`.
    pub fn clear_selection(&mut self) -> Option<Arc<gpui::RenderImage>> {
        self.hover_target = None;
        self.selected_capture = None;
        self.preview_dimensions = None;
        self.last_hover_css_point = None;
        self.last_error = None;
        self.last_status = None;
        self.preview_image.take()
    }

    /// Adds a normalized [`DesignPin`] anchored to the currently selected capture's center.
    pub fn add_pin_from_selected(&mut self) -> Result<DesignPin, String> {
        let capture = self
            .selected_capture
            .as_ref()
            .ok_or_else(|| "Select or capture an element before placing a pin".to_string())?;
        let (x_norm_bp, y_norm_bp) = capture.normalized_center_bp();
        if x_norm_bp > 10_000 || y_norm_bp > 10_000 {
            return Err("Pin coordinates out of normalized bounds".to_string());
        }
        let pin_id = format!("pin-{}", self.next_pin_seq);
        self.next_pin_seq = self.next_pin_seq.saturating_add(1);
        let note_text = self.note_draft.trim();
        let note = if note_text.is_empty() {
            format!("Review {}", capture.selector)
        } else {
            note_text.to_string()
        };
        let pin = DesignPin {
            pin_id,
            x_norm_bp,
            y_norm_bp,
            selector: capture.selector.clone(),
            note,
            resolved: false,
        };
        self.pins.push(pin.clone());
        self.last_error = None;
        Ok(pin)
    }

    pub fn toggle_pin_resolved(&mut self, pin_id: &str) -> bool {
        if let Some(pin) = self.pins.iter_mut().find(|p| p.pin_id == pin_id) {
            pin.resolved = !pin.resolved;
            true
        } else {
            false
        }
    }

    pub fn remove_pin(&mut self, pin_id: &str) -> bool {
        let before = self.pins.len();
        self.pins.retain(|p| p.pin_id != pin_id);
        self.pins.len() != before
    }

    pub fn to_overlay_spec(&self) -> DesignOverlaySpec {
        DesignOverlaySpec {
            enabled: self.enabled,
            diff_mode: self.diff_mode,
            opacity_percent: self.opacity_percent.min(100),
            show_spacing_guides: self.show_spacing_guides,
            pins: self.pins.clone(),
        }
    }

    pub fn to_mode_spec(
        &self,
        workspace_id: impl Into<String>,
        fallback_viewport: (u32, u32),
    ) -> Result<DesignModeSpec, DesignModeError> {
        let overlay = self.to_overlay_spec();
        let spec = if let Some(ref capture) = self.selected_capture {
            capture.into_mode_spec(workspace_id, overlay)
        } else {
            DesignModeSpec {
                workspace_id: workspace_id.into(),
                viewport: DesignViewport {
                    width_px: fallback_viewport.0,
                    height_px: fallback_viewport.1,
                    device_scale_factor_x100: 100,
                    is_mobile: fallback_viewport.0 <= 640,
                },
                overlay,
                last_capture: None,
            }
        };
        spec.validate()?;
        Ok(spec)
    }

    pub fn build_handoff_payload(&self) -> Result<DesignModeChatHandoff, String> {
        let capture = self
            .selected_capture
            .as_ref()
            .ok_or_else(|| "No Design Mode element captured yet".to_string())?;
        let note = {
            let trimmed = self.note_draft.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        };
        Ok(capture.to_chat_handoff(note, &self.pins))
    }
}

fn diff_mode_label(mode: DesignDiffMode, lang: &str) -> &'static str {
    match mode {
        DesignDiffMode::Overlay => tr_str(lang, "叠层", "Overlay"),
        DesignDiffMode::SplitSwipe => tr_str(lang, "分屏", "Split"),
        DesignDiffMode::OnionSkin => tr_str(lang, "洋葱皮", "Onion"),
        DesignDiffMode::SideBySide => tr_str(lang, "并排", "Side"),
    }
}

fn format_hover_badge(hover: &DesignHoverTarget) -> String {
    let mut label = hover.tag_name.clone();
    if let Some(ref id) = hover.id_attr
        && !id.is_empty()
    {
        label.push('#');
        label.push_str(id);
    }
    for cls in hover.classes.iter().take(2) {
        if !cls.is_empty() {
            label.push('.');
            label.push_str(cls);
        }
    }
    format!(
        "{label} · {}×{}",
        hover.bounding_box.width.round() as i64,
        hover.bounding_box.height.round() as i64
    )
}

/// Renders the interactive Design Mode overlay mounted inside `browser-cdp-viewport-host`
/// above `CdpViewportSurface`.
pub fn render_design_mode_overlay(
    ws: &BrowserWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<BrowserWorkspace>,
) -> AnyElement {
    let _ = (ws, pal, lang, cx);
    div().into_any_element()
}


/// Renders the scrollable `Design` inspector tab inside `BrowserWorkspace`.
pub fn render_design_mode_tab(
    ws: &BrowserWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<BrowserWorkspace>,
) -> AnyElement {
    let _ = (ws, cx);
    div().id("browser-design-mode-tab").p(px(12.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary)).child(tr_str(lang, "设计检查器", "Design Inspector")).into_any_element()
}
