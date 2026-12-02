//! Native BGRA8 GPUI browser surface backed by the out-of-process OpenCode CEF 156 sidecar
//! (`bot_browser::engine::CefEngineHost`).
//!
//! Renders CEF offscreen BGRA8 frames (`IOSurface` on macOS, `CpuFrame` on Linux/Windows)
//! directly into [`gpui::RenderImage`] with **zero PNG decode and zero R/B channel swap**,
//! supports OpenCode's centered Device Emulation frame, cursor mapping, full pointer/wheel/key
//! input forwarding, and renders OpenCode's Engine Status views (first-use download prompt,
//! 240px progress bar + MB readout, verifying/paused, plain-language failure + Retry, and
//! unsupported fallback).

use std::sync::Arc;
use std::time::{Duration, Instant};

use bot_browser::backend::BrowserHealthState;
use bot_browser::engine::{
    BgraFrame, CefEngineHost, CursorKind, Device, EngineStatus, PointerBtn, TabSurfaceFrame,
    ENGINE_DOWNLOAD_MB,
};
use futures::channel::mpsc;
use futures::StreamExt;
use gpui::prelude::FluentBuilder;
use gpui::*;
use parking_lot::Mutex;

use crate::theme::TdesktopThemePalette;
use crate::views::app_shell::provider_reauth::open_external_url_in_system_browser;
use crate::views::browser::openbot_browser_chrome::{openbot_browser_icon, OpenBotBrowserIcon};
use crate::views::browser::workspace::resolve_browser_tokio_handle;

/// Converts a CEF native BGRA8 [`BgraFrame`] directly into a GPUI [`RenderImage`] with
/// zero PNG encoding/decoding and zero channel swapping (GPUI 0.2.2 consumes BGRA8 directly).
pub fn bgra_frame_to_render_image(
    frame: &BgraFrame,
) -> Result<(Arc<RenderImage>, (u32, u32)), String> {
    if frame.width == 0 || frame.height == 0 {
        return Err(format!(
            "invalid zero-dimension CEF frame ({}x{})",
            frame.width, frame.height
        ));
    }
    let expected = (frame.width as usize)
        .saturating_mul(frame.height as usize)
        .saturating_mul(4);
    if frame.bgra.len() != expected {
        return Err(format!(
            "CEF BGRA buffer size mismatch: got {}, expected {} ({}x{})",
            frame.bgra.len(),
            expected,
            frame.width,
            frame.height
        ));
    }
    let rgba_container = image::RgbaImage::from_raw(
        frame.width,
        frame.height,
        frame.bgra.as_ref().clone(),
    )
    .ok_or_else(|| "failed to construct RgbaImage wrapper for BGRA8 frame".to_string())?;
    let img_frame = image::Frame::new(rgba_container);
    Ok((
        Arc::new(RenderImage::new(vec![img_frame])),
        (frame.width, frame.height),
    ))
}

/// Computes the drawn rectangle `(x_off, y_off, draw_w, draw_h, css_w, css_h)` inside an area of
/// `(area_w, area_h)` points, either full-bleed (`device = None`) or centered OpenCode device
/// emulation (`device = Some(dev)`).
pub fn compute_surface_draw_rect(
    area_w: f32,
    area_h: f32,
    device: Option<&Device>,
) -> (f32, f32, f32, f32, f32, f32) {
    let aw = if area_w.is_finite() {
        area_w.max(1.0)
    } else {
        1.0
    };
    let ah = if area_h.is_finite() {
        area_h.max(1.0)
    } else {
        1.0
    };
    if let Some(dev) = device {
        let fit = dev.fit([aw, ah]);
        let draw_w = (dev.width as f32 * fit).max(1.0);
        let draw_h = (dev.height as f32 * fit).max(1.0);
        let x_off = ((aw - draw_w) * 0.5).max(0.0);
        let y_off = ((ah - draw_h) * 0.5).max(0.0);
        (x_off, y_off, draw_w, draw_h, dev.width as f32, dev.height as f32)
    } else {
        (0.0, 0.0, aw, ah, aw, ah)
    }
}

/// Maps a GPUI window-space pointer position inside `bounds` into CEF page CSS coordinates,
/// accounting for centered OpenCode device emulation scaling when `device` is active.
pub fn map_point_cef_surface(
    point: Point<Pixels>,
    bounds: Bounds<Pixels>,
    device: Option<&Device>,
) -> (f32, f32) {
    map_point_cef_surface_with_frame(point, bounds, device, None, None)
}

/// Maps a GPUI window-space pointer position inside `bounds` into CEF page CSS coordinates,
/// accounting for both centered OpenCode device emulation AND transient `ObjectFit::Contain`
/// letterboxing whenever a frame's pixel aspect ratio differs from `bounds`.
pub fn map_point_cef_surface_with_frame(
    point: Point<Pixels>,
    bounds: Bounds<Pixels>,
    device: Option<&Device>,
    frame_pixel_size: Option<(u32, u32)>,
    tab_viewport_pt: Option<(f32, f32)>,
) -> (f32, f32) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let bw = f32::from(bounds.size.width).max(1.0);
    let bh = f32::from(bounds.size.height).max(1.0);
    let (x_off, y_off, draw_w, draw_h, css_w, css_h) = if device.is_some() {
        compute_surface_draw_rect(bw, bh, device)
    } else {
        let (css_w, css_h) = tab_viewport_pt
            .filter(|(w, h)| w.is_finite() && h.is_finite() && *w >= 1.0 && *h >= 1.0)
            .unwrap_or((bw, bh));
        if let Some((fw, fh)) = frame_pixel_size.filter(|(w, h)| *w > 0 && *h > 0) {
            let frame_aspect = fw as f32 / fh as f32;
            let bounds_aspect = bw / bh;
            let aspect_matches =
                ((frame_aspect - bounds_aspect).abs() / bounds_aspect.max(0.01)) <= 0.06;
            if !aspect_matches {
                // Match GPUI's `ObjectFit::Contain` centering so clicks still land on target even
                // during a 1-frame resize transition.
                let (draw_w, draw_h) = if frame_aspect > bounds_aspect {
                    (bw, (bw / frame_aspect).max(1.0))
                } else {
                    ((bh * frame_aspect).max(1.0), bh)
                };
                let x_off = ((bw - draw_w) * 0.5).max(0.0);
                let y_off = ((bh - draw_h) * 0.5).max(0.0);
                (x_off, y_off, draw_w, draw_h, css_w, css_h)
            } else {
                (0.0, 0.0, bw, bh, css_w, css_h)
            }
        } else {
            (0.0, 0.0, bw, bh, css_w, css_h)
        }
    };
    let local_x = f32::from(point.x) - ox - x_off;
    let local_y = f32::from(point.y) - oy - y_off;
    let nx = if local_x.is_finite() {
        (local_x / draw_w).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let ny = if local_y.is_finite() {
        (local_y / draw_h).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (nx * css_w, ny * css_h)
}

fn pointer_btn_bit(btn: PointerBtn) -> u8 {
    match btn {
        PointerBtn::Primary => 1 << 0,
        PointerBtn::Middle => 1 << 1,
        PointerBtn::Secondary => 1 << 2,
    }
}

fn gpui_modifiers_to_cef_bits(m: Modifiers) -> u8 {
    let mut bits = 0u8;
    if m.shift {
        bits |= 1 << 0;
    }
    if m.control {
        bits |= 1 << 1;
    }
    if m.alt {
        bits |= 1 << 2;
    }
    if m.platform {
        bits |= 1 << 3;
    }
    bits
}

fn gpui_button_to_cef(btn: MouseButton) -> Option<PointerBtn> {
    match btn {
        MouseButton::Left => Some(PointerBtn::Primary),
        MouseButton::Middle => Some(PointerBtn::Middle),
        MouseButton::Right => Some(PointerBtn::Secondary),
        _ => None,
    }
}

fn cursor_kind_to_gpui(kind: CursorKind) -> CursorStyle {
    match kind {
        CursorKind::Default => CursorStyle::Arrow,
        CursorKind::Pointer => CursorStyle::PointingHand,
        CursorKind::Text => CursorStyle::IBeam,
        CursorKind::Crosshair => CursorStyle::Crosshair,
        CursorKind::ResizeColumn => CursorStyle::ResizeLeftRight,
        CursorKind::ResizeRow => CursorStyle::ResizeUpDown,
        CursorKind::Grab => CursorStyle::OpenHand,
        CursorKind::Grabbing => CursorStyle::ClosedHand,
        CursorKind::NotAllowed => CursorStyle::OperationNotAllowed,
        CursorKind::Move => CursorStyle::Arrow,
    }
}

fn gpui_key_to_named(key: &str) -> Option<&'static str> {
    match key {
        "enter" => Some("Enter"),
        "backspace" => Some("Backspace"),
        "tab" => Some("Tab"),
        "escape" => Some("Escape"),
        "delete" => Some("Delete"),
        "home" => Some("Home"),
        "end" => Some("End"),
        "pageup" => Some("PageUp"),
        "pagedown" => Some("PageDown"),
        "left" => Some("ArrowLeft"),
        "right" => Some("ArrowRight"),
        "up" => Some("ArrowUp"),
        "down" => Some("ArrowDown"),
        "space" => Some(" "),
        "f1" => Some("F1"),
        "f2" => Some("F2"),
        "f3" => Some("F3"),
        "f4" => Some("F4"),
        "f5" => Some("F5"),
        "f6" => Some("F6"),
        "f7" => Some("F7"),
        "f8" => Some("F8"),
        "f9" => Some("F9"),
        "f10" => Some("F10"),
        "f11" => Some("F11"),
        "f12" => Some("F12"),
        _ => None,
    }
}

/// Events emitted by `CefEngineSurface` up to `BrowserWorkspace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CefEngineSurfaceEvent {
    OpenBrowserSettings,
}

/// Interactive GPUI viewport backed by OpenCode's out-of-process CEF 156 sidecar (`CefEngineHost`).
pub struct CefEngineSurface {
    host: Arc<CefEngineHost>,
    tab_id: u64,
    surface_frame: Option<Arc<TabSurfaceFrame>>,
    rendered_frame: Option<Arc<RenderImage>>,
    fallback_preview: Option<Arc<RenderImage>>,
    frame_pixel_size: Option<(u32, u32)>,
    rendered_generation: u64,
    viewport_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    last_sent_viewport: (u32, u32, u32),
    last_scale_factor: f32,
    last_aspect_repair_at: Option<Instant>,
    pressed_buttons_mask: u8,
    last_engine_ready: bool,
    interactive_enabled: bool,
    focus_handle: FocusHandle,
    tokio_handle: Option<tokio::runtime::Handle>,
    palette: TdesktopThemePalette,
    language_id: String,
    wake_generation: u64,
    last_host_state_generation: u64,
    last_frame_notify_at: Instant,
    visible: bool,
    last_user_input_at: Instant,
}

impl EventEmitter<CefEngineSurfaceEvent> for CefEngineSurface {}

impl CefEngineSurface {
    pub fn new(
        host: Arc<CefEngineHost>,
        tab_id: u64,
        tokio_handle: Option<tokio::runtime::Handle>,
        palette: TdesktopThemePalette,
        language_id: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let surface_frame = host.tab_surface(tab_id);
        let initial_ready = host.status().is_ready();
        let initial_state_gen = host.state_generation();
        cx.on_release(|this: &mut Self, cx: &mut App| {
            if let Some(prev) = this.rendered_frame.take() {
                if Arc::strong_count(&prev) <= 1 {
                    cx.drop_image(prev, None);
                }
            }
            this.fallback_preview = None;
        })
        .detach();

        let mut this = Self {
            host,
            tab_id,
            surface_frame,
            rendered_frame: None,
            fallback_preview: None,
            frame_pixel_size: None,
            rendered_generation: 0,
            viewport_bounds: Arc::new(Mutex::new(None)),
            last_sent_viewport: (0, 0, 0),
            last_scale_factor: 2.0,
            last_aspect_repair_at: None,
            pressed_buttons_mask: 0,
            last_engine_ready: initial_ready,
            interactive_enabled: true,
            focus_handle: cx.focus_handle(),
            tokio_handle,
            palette,
            language_id,
            wake_generation: 0,
            last_host_state_generation: initial_state_gen,
            last_frame_notify_at: Instant::now() - Duration::from_secs(1),
            visible: true,
            last_user_input_at: Instant::now() - Duration::from_secs(10),
        };
        this.attach_host_waker(cx);
        this.sync_latest_frame(cx);
        this
    }

    /// Updates whether this browser surface is currently shown and unoccluded. When hidden,
    /// pure video frame uploads are paused to save Metal/GPU texture allocation and CPU copies.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if visible {
            if self.sync_latest_frame(cx) {
                self.last_frame_notify_at = Instant::now();
            }
            cx.notify();
        }
    }

    fn frame_sync_interval(&self) -> Duration {
        if !self.interactive_enabled {
            // AI-watching mode: 10 FPS live preview is plenty smooth and cuts Metal uploads 6x.
            Duration::from_millis(100)
        } else if self.last_user_input_at.elapsed() < Duration::from_millis(1500) {
            // Active human scrolling/typing/hovering: full 60 FPS responsiveness.
            Duration::from_millis(16)
        } else {
            // Passive visible browsing (no recent user input): 30 FPS saves half the GPU copies.
            Duration::from_millis(33)
        }
    }

    fn attach_host_waker(&mut self, cx: &mut Context<Self>) {
        self.wake_generation = self.wake_generation.wrapping_add(1);
        let gen_id = self.wake_generation;
        let (tx, mut rx) = mpsc::unbounded::<()>();
        let waker: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = tx.unbounded_send(());
        });
        self.host.set_waker(waker);

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while rx.next().await.is_some() {
                // Coalesce burst wakes in the channel.
                while rx.try_recv().is_ok() {}

                // Pace pure video frame updates adaptively (60 FPS during active user input,
                // 30 FPS when visible & idle, 10 FPS during AI watch, paused when hidden) while
                // letting tab/engine state transitions pass through immediately.
                let decision = weak
                    .read_with(app, |this, _| {
                        let state_changed =
                            this.host.state_generation() != this.last_host_state_generation;
                        if state_changed {
                            (true, None)
                        } else if !this.visible {
                            (false, None)
                        } else {
                            let interval = this.frame_sync_interval();
                            (true, interval.checked_sub(this.last_frame_notify_at.elapsed()))
                        }
                    })
                    .ok();
                let Some((should_proceed, wait_dur)) = decision else {
                    break;
                };
                if !should_proceed {
                    continue;
                }
                if let Some(d) = wait_dur {
                    if d >= Duration::from_millis(2) {
                        app.background_executor().timer(d).await;
                        while rx.try_recv().is_ok() {}
                    }
                }

                let alive = weak
                    .update(app, |this, cx| {
                        if this.wake_generation != gen_id {
                            return false;
                        }
                        let cur_state_gen = this.host.state_generation();
                        let state_changed = cur_state_gen != this.last_host_state_generation;
                        if state_changed {
                            this.last_host_state_generation = cur_state_gen;
                        }
                        let frame_updated = if this.visible {
                            this.sync_latest_frame(cx)
                        } else {
                            false
                        };
                        if frame_updated || state_changed {
                            this.last_frame_notify_at = Instant::now();
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn host(&self) -> &Arc<CefEngineHost> {
        &self.host
    }

    pub fn tab_id(&self) -> u64 {
        self.tab_id
    }

    pub fn set_tab_id(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        if self.tab_id == tab_id {
            if self.sync_latest_frame(cx) {
                cx.notify();
            }
            return;
        }
        self.tab_id = tab_id;
        self.surface_frame = self.host.tab_surface(tab_id);
        self.rendered_generation = 0;
        self.last_sent_viewport = (0, 0, 0);
        self.last_aspect_repair_at = None;
        self.pressed_buttons_mask = 0;
        if let Some(prev) = self.rendered_frame.take() {
            if Arc::strong_count(&prev) <= 1 {
                cx.drop_image(prev, None);
            }
        }
        self.frame_pixel_size = None;
        // Proactively push our known desktop pane size to the newly selected tab BEFORE first
        // paint so tab opens/switches never flash a wide `1280x800` letterboxed window.
        if let Some(bounds) = *self.viewport_bounds.lock() {
            let raw_w = f32::from(bounds.size.width);
            let raw_h = f32::from(bounds.size.height);
            if raw_w.is_finite() && raw_h.is_finite() && raw_w >= 120.0 && raw_h >= 120.0 {
                let w = raw_w.round().max(120.0) as u32;
                let h = raw_h.round().max(120.0) as u32;
                let scale = self.last_scale_factor.clamp(1.0, 4.0);
                let scale_q = (scale * 100.0).round() as u32;
                self.last_sent_viewport = (w, h, scale_q);
                self.host
                    .resize_from_ui(tab_id, w as f32, h as f32, scale, false);
            }
        }
        self.sync_latest_frame(cx);
        cx.notify();
    }

    /// Sets a cached preview image for the active tab so tab switching never flashes an empty
    /// "Ready" screen while waiting a frame for the CEF compositor to deliver a fresh BGRA buffer.
    pub fn set_fallback_preview(
        &mut self,
        preview: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) {
        self.fallback_preview = preview;
        cx.notify();
    }

    pub fn is_interactive_enabled(&self) -> bool {
        self.interactive_enabled
    }

    pub fn set_interactive_enabled(&mut self, enabled: bool) {
        self.interactive_enabled = enabled;
        if !enabled {
            self.pressed_buttons_mask = 0;
        }
    }

    pub fn set_palette(
        &mut self,
        palette: TdesktopThemePalette,
        language_id: String,
        cx: &mut Context<Self>,
    ) {
        self.palette = palette;
        self.language_id = language_id;
        self.host
            .set_color_scheme(palette.openbot_palette().scheme.is_dark());
        cx.notify();
    }

    pub fn rendered_image(&self) -> Option<&Arc<RenderImage>> {
        self.rendered_frame.as_ref().or(self.fallback_preview.as_ref())
    }

    pub fn frame_pixel_size(&self) -> Option<(u32, u32)> {
        self.frame_pixel_size
    }

    pub fn frame_generation(&self) -> u64 {
        self.rendered_generation
    }

    pub fn viewport_bounds(&self) -> Option<Bounds<Pixels>> {
        *self.viewport_bounds.lock()
    }

    pub fn sync_latest_frame(&mut self, cx: &mut Context<Self>) -> bool {
        let host_sf = self.host.tab_surface(self.tab_id);
        match (&self.surface_frame, &host_sf) {
            (Some(cur), Some(latest)) if Arc::ptr_eq(cur, latest) => {}
            (_, Some(latest)) => {
                // Tab surface was newly created or replaced by `respawn_tab` on the exact same
                // `tab_id`: rebind immediately and reset generation so the first new frame renders.
                self.surface_frame = Some(Arc::clone(latest));
                self.rendered_generation = 0;
                self.last_aspect_repair_at = None;
            }
            (Some(_), None) => {
                self.surface_frame = None;
                return false;
            }
            (None, None) => return false,
        }
        let Some(ref sf) = self.surface_frame else {
            return false;
        };
        let generation = sf.generation();
        if generation == 0 || generation == self.rendered_generation {
            return false;
        }
        let Some(frame) = sf.latest() else {
            return false;
        };
        match bgra_frame_to_render_image(&frame) {
            Ok((img, dims)) => {
                if let Some(prev) = self.rendered_frame.replace(img) {
                    if Arc::strong_count(&prev) <= 1 {
                        cx.drop_image(prev, None);
                    }
                }
                self.fallback_preview = None;
                self.frame_pixel_size = Some(dims);
                self.rendered_generation = generation;
                true
            }
            Err(_) => false,
        }
    }

    fn frame_matches_bounds_aspect(&self, bounds: Bounds<Pixels>) -> bool {
        let Some((fw, fh)) = self.frame_pixel_size else {
            return true;
        };
        let bw = f32::from(bounds.size.width);
        let bh = f32::from(bounds.size.height);
        if fw == 0 || fh == 0 || bw < 1.0 || bh < 1.0 {
            return true;
        }
        let frame_aspect = fw as f32 / fh as f32;
        let bounds_aspect = bw / bh;
        ((frame_aspect - bounds_aspect).abs() / bounds_aspect.max(0.01)) <= 0.06
    }

    fn sync_bounds_and_resize(&mut self, bounds: Bounds<Pixels>, scale: f32) {
        let raw_w = f32::from(bounds.size.width);
        let raw_h = f32::from(bounds.size.height);
        if !raw_w.is_finite() || !raw_h.is_finite() || raw_w < 120.0 || raw_h < 120.0 {
            // Skip transient GPUI layout/collapse bounds so CEF never receives a degenerate
            // tiny viewport that breaks page layout or produces blank frames.
            return;
        }
        *self.viewport_bounds.lock() = Some(bounds);
        let clamped_scale = scale.clamp(1.0, 4.0);
        self.last_scale_factor = clamped_scale;
        let is_ready = self.host.status().is_ready();
        if is_ready && !self.last_engine_ready {
            self.last_sent_viewport = (0, 0, 0);
            self.last_aspect_repair_at = None;
        }
        self.last_engine_ready = is_ready;

        let w = raw_w.round().max(120.0) as u32;
        let h = raw_h.round().max(120.0) as u32;
        let scale_q = (clamped_scale * 100.0).round() as u32;
        if (w, h, scale_q) != self.last_sent_viewport {
            self.last_sent_viewport = (w, h, scale_q);
            self.last_aspect_repair_at = None;
            self.host
                .resize_from_ui(self.tab_id, w as f32, h as f32, clamped_scale, false);
        } else if is_ready {
            // Self-heal if a programmatic resize or dropped post-resize Mach frame left the
            // rendered image stuck at a mismatched aspect ratio (floating letterboxed window).
            let tab_snap = self.host.tab(self.tab_id);
            let is_plain_adaptive = tab_snap.as_ref().is_some_and(|t| t.device.is_none());
            if is_plain_adaptive {
                let aspect_drifted =
                    self.rendered_frame.is_some() && !self.frame_matches_bounds_aspect(bounds);
                let vp_drifted = tab_snap.as_ref().is_some_and(|t| {
                    (t.viewport_pt.0 - w as f32).abs() > 2.0
                        || (t.viewport_pt.1 - h as f32).abs() > 2.0
                });
                let missing_frame_kick =
                    self.rendered_frame.is_none() && tab_snap.as_ref().is_some_and(|t| !t.loading);
                let min_interval = if aspect_drifted || vp_drifted {
                    Duration::from_millis(350)
                } else {
                    Duration::from_millis(1200)
                };
                if (aspect_drifted || vp_drifted || missing_frame_kick)
                    && self
                        .last_aspect_repair_at
                        .is_none_or(|at| at.elapsed() >= min_interval)
                {
                    self.last_aspect_repair_at = Some(Instant::now());
                    self.host
                        .resize_from_ui(self.tab_id, w as f32, h as f32, clamped_scale, true);
                }
            }
        }
    }

    fn external_url_for_tab(&self) -> Option<String> {
        let tab = self.host.tab(self.tab_id)?;
        let trimmed = tab.url.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            Some(trimmed.to_string())
        } else {
            None
        }
    }

    fn render_engine_status_view(
        &self,
        status: EngineStatus,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = self.palette.openbot_palette();
        let is_zh = self.language_id.starts_with("zh");
        let external_url = self.external_url_for_tab();

        let make_external_btn = |url_opt: Option<String>| -> Option<Stateful<Div>> {
            let url = url_opt?;
            Some(
                div()
                    .id("browser-open-external-btn")
                    .h(px(30.0))
                    .px(px(14.0))
                    .rounded(px(6.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_strong_hairline())
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = open_external_url_in_system_browser(&url);
                        cx.stop_propagation();
                    })
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::ExternalLink,
                        13.0,
                        ob.text_secondary(),
                    ))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .child(if is_zh {
                                "在系统浏览器中打开"
                            } else {
                                "Open in system browser"
                            }),
                    ),
            )
        };

        let render_progress =
            |label: String, bytes: Option<(u64, Option<u64>)>, frac: f32, ext: Option<Stateful<Div>>| {
                let bar_w = 240.0_f32;
                let fill_w = (bar_w * frac.clamp(0.03, 1.0)).max(6.0);
                let mb_text = bytes.map(|(downloaded, total)| {
                    let done_mb = (downloaded as f64 / 1_000_000.0).floor() as u64;
                    match total.filter(|&t| t > 0) {
                        Some(tot) => {
                            let tot_mb = ((tot as f64 / 1_000_000.0).round() as u64).max(1);
                            format!("{done_mb} / {tot_mb} MB")
                        }
                        None => format!("{done_mb} MB"),
                    }
                });
                div()
                    .id("browser-installing")
                    .flex_1()
                    .size_full()
                    .bg(ob.bg_canvas())
                    .p(px(28.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .w(px(bar_w))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(ob.text_secondary())
                                    .child(label),
                            )
                            .when_some(mb_text, |row, txt| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(txt),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("browser-dl-track")
                            .w(px(bar_w))
                            .h(px(5.0))
                            .rounded(px(2.5))
                            .overflow_hidden()
                            .bg(ob.bg_control_hover())
                            .child(
                                div()
                                    .id("browser-dl-fill")
                                    .w(px(fill_w))
                                    .h(px(5.0))
                                    .rounded(px(2.5))
                                    .bg(ob.accent()),
                            ),
                    )
                    .when_some(ext, |col, btn| col.child(div().mt(px(6.0)).child(btn)))
                    .into_any_element()
            };

        let make_settings_btn = |id: &'static str, cx: &mut Context<Self>| -> Stateful<Div> {
            div()
                .id(id)
                .h(px(30.0))
                .px(px(14.0))
                .rounded(px(6.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .hover(|s| s.bg(ob.bg_control_hover()))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| {
                        cx.emit(CefEngineSurfaceEvent::OpenBrowserSettings);
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .child(if is_zh {
                            "浏览器设置"
                        } else {
                            "Browser settings"
                        }),
                )
        };

        match status {
            EngineStatus::NotInstalled => {
                let ext = make_external_btn(external_url);
                let settings_btn = make_settings_btn("browser-not-installed-settings-btn", cx);
                let host = Arc::clone(&self.host);
                let tokio_handle = self.tokio_handle.clone();
                let dl_btn = div()
                    .id("browser-download-btn")
                    .h(px(30.0))
                    .px(px(14.0))
                    .rounded(px(6.0))
                    .bg(ob.accent())
                    .hover(|s| s.bg(ob.accent_hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let handle = resolve_browser_tokio_handle(tokio_handle.as_ref());
                        host.start_install(&handle);
                        cx.stop_propagation();
                    })
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::Download,
                        13.5,
                        rgb(0xffffff),
                    ))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xffffff))
                            .child(if is_zh { "下载浏览器引擎" } else { "Download" }),
                    );

                div()
                    .id("browser-download-prompt")
                    .flex_1()
                    .size_full()
                    .bg(ob.bg_canvas())
                    .p(px(28.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(14.0))
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::Globe2,
                        24.0,
                        ob.text_muted(),
                    ))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .child(if is_zh {
                                format!("需要下载内置 Chromium 引擎（约 {ENGINE_DOWNLOAD_MB} MB）")
                            } else {
                                format!(
                                    "Requires the built-in browser engine (~{ENGINE_DOWNLOAD_MB} MB)"
                                )
                            }),
                    )
                    .child(
                        div()
                            .max_w(px(360.0))
                            .text_size(px(12.0))
                            .text_color(ob.text_secondary())
                            .text_center()
                            .child(if is_zh {
                                "基于独立 CEF 156 进程渲染，支持完整网页、设备模拟、页内查找和 AI 协作。"
                            } else {
                                "Out-of-process CEF 156 engine with full web rendering, device emulation, find in page, and agent collaboration."
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_center()
                            .gap(px(8.0))
                            .child(dl_btn)
                            .when_some(ext, |row, btn| row.child(btn))
                            .child(settings_btn),
                    )
                    .into_any_element()
            }
            EngineStatus::Downloading {
                downloaded_bytes,
                total_bytes,
            } => {
                let frac = total_bytes
                    .filter(|&t| t > 0)
                    .map_or(0.25, |t| (downloaded_bytes as f32 / t as f32).clamp(0.03, 1.0));
                render_progress(
                    if is_zh {
                        "正在下载浏览器引擎…".to_string()
                    } else {
                        "Downloading browser engine…".to_string()
                    },
                    Some((downloaded_bytes, total_bytes)),
                    frac,
                    make_external_btn(external_url),
                )
            }
            EngineStatus::Verifying => render_progress(
                if is_zh {
                    "正在校验并解压浏览器引擎…".to_string()
                } else {
                    "Verifying browser engine…".to_string()
                },
                None,
                1.0,
                make_external_btn(external_url),
            ),
            EngineStatus::Connecting => render_progress(
                if is_zh {
                    "正在启动内置浏览器引擎…".to_string()
                } else {
                    "Starting built-in browser engine…".to_string()
                },
                None,
                0.65,
                make_external_btn(external_url),
            ),
            EngineStatus::Paused(reason) => render_progress(
                reason.describe(is_zh).to_string(),
                None,
                0.25,
                make_external_btn(external_url),
            ),
            EngineStatus::Failed(failure) => {
                let ext = make_external_btn(external_url);
                let settings_btn = make_settings_btn("browser-failed-settings-btn", cx);
                let retry_btn = failure.fault.retryable().then(|| {
                    let host = Arc::clone(&self.host);
                    let tokio_handle = self.tokio_handle.clone();
                    div()
                        .id("browser-retry-btn")
                        .h(px(30.0))
                        .px(px(14.0))
                        .rounded(px(6.0))
                        .bg(ob.accent())
                        .hover(|s| s.bg(ob.accent_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let handle = resolve_browser_tokio_handle(tokio_handle.as_ref());
                            host.start_install(&handle);
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xffffff))
                                .child(if is_zh { "重试" } else { "Retry" }),
                        )
                });
                let repair_btn = {
                    let host = Arc::clone(&self.host);
                    let tokio_handle = self.tokio_handle.clone();
                    div()
                        .id("browser-repair-btn")
                        .h(px(30.0))
                        .px(px(14.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_strong_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let handle = resolve_browser_tokio_handle(tokio_handle.as_ref());
                            host.reinstall_engine(&handle);
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .child(if is_zh {
                                    "修复并重装"
                                } else {
                                    "Repair engine"
                                }),
                        )
                };
                let desc = failure.fault.describe(is_zh);
                let detail = failure.detail.clone();
                div()
                    .id("browser-download-failed")
                    .flex_1()
                    .size_full()
                    .bg(ob.bg_canvas())
                    .p(px(28.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(12.0))
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::TriangleAlert,
                        22.0,
                        ob.warning(),
                    ))
                    .child(
                        div()
                            .max_w(px(420.0))
                            .text_size(px(12.5))
                            .text_color(ob.text_secondary())
                            .text_center()
                            .child(desc),
                    )
                    .when_some(detail, |col, err_tail| {
                        col.child(
                            div()
                                .max_w(px(480.0))
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_surface())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .text_size(px(11.0))
                                .text_color(ob.text_muted())
                                .child(err_tail),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_center()
                            .gap(px(8.0))
                            .when_some(retry_btn, |row, btn| row.child(btn))
                            .child(repair_btn)
                            .when_some(ext, |row, btn| row.child(btn))
                            .child(settings_btn),
                    )
                    .into_any_element()
            }
            EngineStatus::Unsupported => {
                let ext = make_external_btn(external_url);
                div()
                    .id("browser-unsupported")
                    .flex_1()
                    .size_full()
                    .bg(ob.bg_canvas())
                    .p(px(28.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.0))
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::Globe2,
                        22.0,
                        ob.text_muted(),
                    ))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .child(if is_zh {
                                "当前平台暂不支持内置浏览器引擎"
                            } else {
                                "Built-in browser unavailable on this platform"
                            }),
                    )
                    .when_some(ext, |col, btn| col.child(div().mt(px(4.0)).child(btn)))
                    .into_any_element()
            }
            _ => {
                let _ = cx;
                div().flex_1().size_full().bg(ob.bg_canvas()).into_any_element()
            }
        }
    }
}

impl Focusable for CefEngineSurface {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for CefEngineSurface {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_latest_frame(cx);

        let status = self.host.status();
        match status {
            EngineStatus::NotInstalled
            | EngineStatus::Downloading { .. }
            | EngineStatus::Verifying
            | EngineStatus::Paused(_)
            | EngineStatus::Failed(_)
            | EngineStatus::Unsupported => {
                return self.render_engine_status_view(status, cx);
            }
            EngineStatus::Connecting if self.rendered_frame.is_none() => {
                return self.render_engine_status_view(status, cx);
            }
            EngineStatus::Unchecked
            | EngineStatus::Installed
            | EngineStatus::Connecting
            | EngineStatus::Ready => {}
        }

        let ob = self.palette.openbot_palette();
        let is_zh = self.language_id.starts_with("zh");
        let tab_snap = self.host.tab(self.tab_id);
        let cursor = tab_snap
            .as_ref()
            .map(|t| cursor_kind_to_gpui(t.cursor))
            .unwrap_or(CursorStyle::Arrow);
        let device = tab_snap.as_ref().and_then(|t| t.device.clone());
        let entity = cx.entity().clone();
        let scale_factor = window.scale_factor();

        let rendered_opt = self.rendered_frame.clone();
        let fallback_opt = self.fallback_preview.clone();
        let last_bounds = *self.viewport_bounds.lock();
        let fit_mode = match last_bounds {
            Some(bounds) if !self.frame_matches_bounds_aspect(bounds) => ObjectFit::Contain,
            _ => ObjectFit::Fill,
        };

        let page_content: AnyElement = if let Some(render_img) = rendered_opt {
            if let Some(ref dev) = device {
                let (aw, ah) = last_bounds
                    .map(|b| (f32::from(b.size.width), f32::from(b.size.height)))
                    .unwrap_or((1280.0, 800.0));
                let (_xo, _yo, draw_w, draw_h, _, _) =
                    compute_surface_draw_rect(aw, ah, Some(dev));
                div()
                    .id("browser-device-stage")
                    .size_full()
                    .bg(ob.bg_frame())
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("browser-device-frame")
                            .w(px(draw_w))
                            .h(px(draw_h))
                            .rounded(px(6.0))
                            .overflow_hidden()
                            .border_1()
                            .border_color(ob.border_strong_hairline())
                            .shadow_lg()
                            .bg(rgb(0xffffff))
                            .child(
                                img(render_img)
                                    .size_full()
                                    .object_fit(ObjectFit::Fill),
                            ),
                    )
                    .into_any_element()
            } else {
                img(render_img)
                    .size_full()
                    .object_fit(fit_mode)
                    .into_any_element()
            }
        } else if let Some(fallback_img) = fallback_opt {
            img(fallback_img)
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            let connecting_msg = if matches!(status, EngineStatus::Connecting) {
                if is_zh {
                    "正在启动浏览器引擎…"
                } else {
                    "Starting browser engine…"
                }
            } else if tab_snap.as_ref().is_some_and(|t| t.loading) {
                if is_zh {
                    "正在加载页面…"
                } else {
                    "Loading page…"
                }
            } else if is_zh {
                "准备就绪"
            } else {
                "Ready"
            };
            div()
                .size_full()
                .bg(ob.bg_canvas())
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .child(openbot_browser_icon(
                    OpenBotBrowserIcon::Globe2,
                    22.0,
                    ob.text_muted(),
                ))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(ob.text_secondary())
                        .child(connecting_msg),
                )
                .into_any_element()
        };

        let dev_for_move = device.clone();
        let dev_for_down = device.clone();
        let dev_for_up = device.clone();
        let dev_for_wheel = device;

        let health_report = self.host.tab_health(self.tab_id);
        let tab_missing = tab_snap.is_none() && status.is_ready();
        let tab_viewport_pt = tab_snap.as_ref().map(|t| t.viewport_pt);
        let active_dialog = tab_snap
            .as_ref()
            .and_then(|t| t.prompts.dialog.open())
            .cloned();
        let load_error_text = tab_snap.as_ref().and_then(|t| t.load_error.clone());
        let show_crash_overlay = tab_missing
            || load_error_text.is_some()
            || matches!(
                health_report.state,
                BrowserHealthState::RendererCrashed | BrowserHealthState::EngineHung
            );
        let show_stalled_pill = !show_crash_overlay
            && active_dialog.is_none()
            && health_report.state == BrowserHealthState::FrameStalled;

        let dialog_bar_el: Option<AnyElement> = active_dialog.map(|dlg| {
            let host_ok = Arc::clone(&self.host);
            let host_cancel = Arc::clone(&self.host);
            let tab_id = self.tab_id;
            let dlg_id = dlg.id;
            let default_text = dlg.default_text.clone();
            let title_prefix = if dlg.origin.trim().is_empty() {
                if is_zh {
                    "页面提示"
                } else {
                    "Page dialog"
                }
                .to_string()
            } else {
                dlg.origin.clone()
            };
            let body_msg = if dlg.message.trim().is_empty() {
                if is_zh {
                    "该页面弹出一个需要确认的对话框".to_string()
                } else {
                    "This page opened a blocking dialog".to_string()
                }
            } else {
                dlg.message.clone()
            };
            div()
                .id("browser-cef-dialog-bar")
                .absolute()
                .top(px(8.0))
                .left(px(12.0))
                .right(px(12.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.warning())
                .shadow_md()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.warning())
                                .child(title_prefix),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(ob.text_primary())
                                .truncate()
                                .child(body_msg),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .flex_shrink_0()
                        .child(
                            div()
                                .id("browser-cef-dialog-cancel")
                                .h(px(26.0))
                                .px(px(10.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.5))
                                .text_color(ob.text_secondary())
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    host_cancel.answer_dialog(
                                        tab_id,
                                        dlg_id,
                                        false,
                                        String::new(),
                                        false,
                                    );
                                    cx.stop_propagation();
                                })
                                .child(if is_zh { "取消" } else { "Cancel" }),
                        )
                        .child(
                            div()
                                .id("browser-cef-dialog-ok")
                                .h(px(26.0))
                                .px(px(10.0))
                                .rounded(px(6.0))
                                .bg(ob.accent())
                                .hover(|s| s.bg(ob.accent_hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xffffff))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    host_ok.answer_dialog(
                                        tab_id,
                                        dlg_id,
                                        true,
                                        default_text.clone(),
                                        false,
                                    );
                                    cx.stop_propagation();
                                })
                                .child(if is_zh { "确定" } else { "OK" }),
                        ),
                )
                .into_any_element()
        });

        let crash_overlay_el: Option<AnyElement> = show_crash_overlay.then(|| {
            let host_reload = Arc::clone(&self.host);
            let host_restart = Arc::clone(&self.host);
            let tab_id = self.tab_id;
            let headline = if tab_missing {
                if is_zh {
                    "此标签页连接已断开"
                } else {
                    "This browser tab was disconnected"
                }
            } else {
                match health_report.state {
                    BrowserHealthState::RendererCrashed => {
                        if is_zh {
                            "浏览器页面渲染进程意外中断"
                        } else {
                            "Browser page renderer crashed"
                        }
                    }
                    BrowserHealthState::EngineHung => {
                        if is_zh {
                            "内置浏览器引擎无响应"
                        } else {
                            "Built-in browser engine unresponsive"
                        }
                    }
                    _ => {
                        if is_zh {
                            "页面加载出现问题"
                        } else {
                            "Page failed to load"
                        }
                    }
                }
            };
            let detail = load_error_text.unwrap_or_else(|| health_report.summary.clone());
            let mut crash_bg = ob.bg_canvas();
            crash_bg.a = 0.92;
            div()
                .id("browser-cef-crash-overlay")
                .absolute()
                .inset_0()
                .bg(crash_bg)
                .p(px(24.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(openbot_browser_icon(
                    OpenBotBrowserIcon::TriangleAlert,
                    24.0,
                    ob.warning(),
                ))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .text_center()
                        .child(headline),
                )
                .when(!detail.trim().is_empty(), |col| {
                    col.child(
                        div()
                            .max_w(px(420.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .text_size(px(11.5))
                            .text_color(ob.text_secondary())
                            .text_center()
                            .child(detail),
                    )
                })
                .child(
                    div()
                        .mt(px(4.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("browser-cef-overlay-reload")
                                .h(px(30.0))
                                .px(px(14.0))
                                .rounded(px(6.0))
                                .bg(ob.accent())
                                .hover(|s| s.bg(ob.accent_hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xffffff))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    if !host_reload.respawn_tab(tab_id, None) {
                                        host_reload.reload(tab_id, true);
                                    }
                                    cx.stop_propagation();
                                })
                                .child(if is_zh { "重新加载" } else { "Reload" }),
                        )
                        .child(
                            div()
                                .id("browser-cef-overlay-restart")
                                .h(px(30.0))
                                .px(px(14.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    host_restart.restart_engine();
                                    cx.stop_propagation();
                                })
                                .child(if is_zh {
                                    "重启引擎"
                                } else {
                                    "Restart engine"
                                }),
                        ),
                )
                .into_any_element()
        });

        let stalled_pill_el: Option<AnyElement> = show_stalled_pill.then(|| {
            let host_reload = Arc::clone(&self.host);
            let tab_id = self.tab_id;
            div()
                .id("browser-cef-stalled-pill")
                .absolute()
                .bottom(px(12.0))
                .right(px(12.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(999.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.warning())
                .shadow_md()
                .flex()
                .items_center()
                .gap(px(8.0))
                .cursor_pointer()
                .hover(|s| s.bg(ob.bg_control_hover()))
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    if !host_reload.respawn_tab(tab_id, None) {
                        host_reload.reload(tab_id, true);
                    }
                    cx.stop_propagation();
                })
                .child(openbot_browser_icon(
                    OpenBotBrowserIcon::TriangleAlert,
                    13.0,
                    ob.warning(),
                ))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .child(if is_zh {
                            "页面加载缓慢 · 重建刷新"
                        } else {
                            "Page slow · Recreate tab"
                        }),
                )
                .into_any_element()
        });

        div()
            .id("browser-cef-surface")
            .track_focus(&self.focus_handle)
            .relative()
            .flex_1()
            .size_full()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .overflow_hidden()
            .bg(ob.bg_canvas())
            .cursor(cursor)
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, _| {
                if !this.interactive_enabled {
                    return;
                }
                this.last_user_input_at = Instant::now();
                let Some(bounds) = *this.viewport_bounds.lock() else {
                    return;
                };
                let (x, y) = map_point_cef_surface_with_frame(
                    ev.position,
                    bounds,
                    dev_for_move.as_ref(),
                    this.frame_pixel_size,
                    tab_viewport_pt,
                );
                let mods = gpui_modifiers_to_cef_bits(ev.modifiers);
                // Self-heal lost mouse-up events (e.g. dragging out of the narrow split pane or
                // macOS NSOpenPanel stealing focus) so CEF's held_buttons never wedges a tab.
                if ev.pressed_button.is_none() && this.pressed_buttons_mask != 0 {
                    let stale = this.pressed_buttons_mask;
                    this.pressed_buttons_mask = 0;
                    for btn in [PointerBtn::Primary, PointerBtn::Middle, PointerBtn::Secondary] {
                        if (stale & pointer_btn_bit(btn)) != 0 {
                            this.host
                                .send_mouse_button(this.tab_id, x, y, btn, true, 1, mods);
                        }
                    }
                }
                this.host.send_mouse_move(this.tab_id, x, y, mods, false);
            }))
            .on_any_mouse_down(cx.listener(move |this, ev: &MouseDownEvent, window, _| {
                if !this.interactive_enabled {
                    return;
                }
                this.focus_handle.focus(window);
                let Some(btn) = gpui_button_to_cef(ev.button) else {
                    return;
                };
                let Some(bounds) = *this.viewport_bounds.lock() else {
                    return;
                };
                let (x, y) = map_point_cef_surface_with_frame(
                    ev.position,
                    bounds,
                    dev_for_down.as_ref(),
                    this.frame_pixel_size,
                    tab_viewport_pt,
                );
                let mods = gpui_modifiers_to_cef_bits(ev.modifiers);
                let bit = pointer_btn_bit(btn);
                if (this.pressed_buttons_mask & bit) != 0 {
                    this.host
                        .send_mouse_button(this.tab_id, x, y, btn, true, 1, mods);
                }
                this.pressed_buttons_mask |= bit;
                this.host.send_mouse_button(
                    this.tab_id,
                    x,
                    y,
                    btn,
                    false,
                    ev.click_count.max(1) as u32,
                    mods,
                );
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener({
                    let dev = dev_for_up.clone();
                    move |this, ev: &MouseUpEvent, _, _| {
                        this.pressed_buttons_mask &= !pointer_btn_bit(PointerBtn::Primary);
                        if !this.interactive_enabled {
                            return;
                        }
                        if let Some(bounds) = *this.viewport_bounds.lock() {
                            let (x, y) = map_point_cef_surface_with_frame(
                                ev.position,
                                bounds,
                                dev.as_ref(),
                                this.frame_pixel_size,
                                tab_viewport_pt,
                            );
                            let mods = gpui_modifiers_to_cef_bits(ev.modifiers);
                            this.host.send_mouse_button(
                                this.tab_id,
                                x,
                                y,
                                PointerBtn::Primary,
                                true,
                                ev.click_count.max(1) as u32,
                                mods,
                            );
                        }
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener({
                    let dev = dev_for_up.clone();
                    move |this, ev: &MouseUpEvent, _, _| {
                        this.pressed_buttons_mask &= !pointer_btn_bit(PointerBtn::Secondary);
                        if !this.interactive_enabled {
                            return;
                        }
                        if let Some(bounds) = *this.viewport_bounds.lock() {
                            let (x, y) = map_point_cef_surface_with_frame(
                                ev.position,
                                bounds,
                                dev.as_ref(),
                                this.frame_pixel_size,
                                tab_viewport_pt,
                            );
                            let mods = gpui_modifiers_to_cef_bits(ev.modifiers);
                            this.host.send_mouse_button(
                                this.tab_id,
                                x,
                                y,
                                PointerBtn::Secondary,
                                true,
                                ev.click_count.max(1) as u32,
                                mods,
                            );
                        }
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(move |this, ev: &MouseUpEvent, _, _| {
                    this.pressed_buttons_mask &= !pointer_btn_bit(PointerBtn::Middle);
                    if !this.interactive_enabled {
                        return;
                    }
                    if let Some(bounds) = *this.viewport_bounds.lock() {
                        let (x, y) = map_point_cef_surface_with_frame(
                            ev.position,
                            bounds,
                            dev_for_up.as_ref(),
                            this.frame_pixel_size,
                            tab_viewport_pt,
                        );
                        let mods = gpui_modifiers_to_cef_bits(ev.modifiers);
                        this.host.send_mouse_button(
                            this.tab_id,
                            x,
                            y,
                            PointerBtn::Middle,
                            true,
                            ev.click_count.max(1) as u32,
                            mods,
                        );
                    }
                }),
            )
            .on_scroll_wheel(cx.listener(move |this, ev: &ScrollWheelEvent, _, cx| {
                if !this.interactive_enabled {
                    return;
                }
                this.last_user_input_at = Instant::now();
                let Some(bounds) = *this.viewport_bounds.lock() else {
                    return;
                };
                let (x, y) = map_point_cef_surface_with_frame(
                    ev.position,
                    bounds,
                    dev_for_wheel.as_ref(),
                    this.frame_pixel_size,
                    tab_viewport_pt,
                );
                let (dx, dy) = match ev.delta {
                    ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
                    ScrollDelta::Lines(l) => (l.x * 40.0, l.y * 40.0),
                };
                if ev.modifiers.control || ev.modifiers.platform {
                    if dy > 0.0 {
                        this.host.zoom_in(this.tab_id);
                    } else if dy < 0.0 {
                        this.host.zoom_out(this.tab_id);
                    }
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                let mods = gpui_modifiers_to_cef_bits(ev.modifiers);
                this.host.send_wheel(this.tab_id, x, y, dx, dy, mods);
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if !this.interactive_enabled {
                    return;
                }
                this.last_user_input_at = Instant::now();
                let key = ev.keystroke.key.as_str();
                let m = ev.keystroke.modifiers;
                let primary = if cfg!(target_os = "macos") {
                    m.platform
                } else {
                    m.control
                };
                if primary && !m.alt && !m.shift {
                    if key.eq_ignore_ascii_case("c") {
                        this.host.copy_selection(this.tab_id, false);
                        cx.stop_propagation();
                        return;
                    }
                    if key.eq_ignore_ascii_case("x") {
                        this.host.copy_selection(this.tab_id, true);
                        cx.stop_propagation();
                        return;
                    }
                    if key.eq_ignore_ascii_case("v") {
                        if let Some(clip) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            this.host.paste_text(this.tab_id, clip);
                            cx.stop_propagation();
                            return;
                        }
                    }
                }
                let mods = gpui_modifiers_to_cef_bits(m);
                let named = gpui_key_to_named(key).map(str::to_string);
                let text = if named.is_some() {
                    if key == "space" {
                        Some(" ".to_string())
                    } else {
                        None
                    }
                } else {
                    ev.keystroke.key_char.clone()
                };
                let fallback_named = if named.is_none() && text.is_none() {
                    Some(key.to_string())
                } else {
                    named
                };
                this.host
                    .send_key(this.tab_id, true, text, fallback_named, mods);
            }))
            .on_key_up(cx.listener(|this, ev: &KeyUpEvent, _, _| {
                if !this.interactive_enabled {
                    return;
                }
                let key = ev.keystroke.key.as_str();
                let mods = gpui_modifiers_to_cef_bits(ev.keystroke.modifiers);
                let named = gpui_key_to_named(key)
                    .map(str::to_string)
                    .or_else(|| Some(key.to_string()));
                this.host.send_key(this.tab_id, false, None, named, mods);
            }))
            .child(page_content)
            .child(
                canvas(
                    |bounds, _, _| bounds,
                    move |bounds, _, _, cx| {
                        entity.update(cx, |this, _| {
                            this.sync_bounds_and_resize(bounds, scale_factor);
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
            .when_some(dialog_bar_el, |root, bar| root.child(bar))
            .when_some(crash_overlay_el, |root, overlay| root.child(overlay))
            .when_some(stalled_pill_el, |root, pill| root.child(pill))
            .into_any_element()
    }
}
