//! Cross-platform and headless GPUI viewport rendering `gpui::RenderImage` PNG frames
//! from a [`BrowserSessionBackend`] and forwarding pointer/scroll/keyboard inputs.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use bot_browser::{
    BrowserSessionBackend, KeyEventKind, KeyInputEvent, PointerButton, PointerEventKind,
    PointerInputEvent, resolve_key_chord,
};
use futures::channel::oneshot;
use gpui::{
    canvas, div, img, point, px, rgb, size, AsyncApp, Bounds, Context, ElementInputHandler,
    EntityInputHandler, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    KeyUpEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit,
    ParentElement, Pixels, Point, Render, ScrollDelta, ScrollWheelEvent, Styled, StyledImage,
    UTF16Selection, WeakEntity, Window,
};
use parking_lot::Mutex;

use crate::views::tdesktop_theme::{tr_str, TdesktopThemeMode, TdesktopThemePalette};

static FALLBACK_BROWSER_TOKIO_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

fn resolve_tokio_handle(preferred: Option<&tokio::runtime::Handle>) -> tokio::runtime::Handle {
    if let Some(h) = preferred {
        return h.clone();
    }
    if let Ok(h) = tokio::runtime::Handle::try_current() {
        return h;
    }
    FALLBACK_BROWSER_TOKIO_RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("build fallback Tokio runtime for CdpViewportSurface")
        })
        .handle()
        .clone()
}

async fn run_on_tokio<F, T>(handle: &tokio::runtime::Handle, fut: F) -> Result<T, String>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    handle.spawn(async move {
        let out = fut.await;
        let _ = tx.send(out);
    });
    rx.await
        .map_err(|_| "browser backend Tokio task dropped before completion".to_string())
}

/// Decodes PNG screenshot bytes into a BGRA8 [`gpui::RenderImage`] off the UI thread.
pub fn decode_png_to_render_image(
    png_bytes: &[u8],
) -> Result<(Arc<gpui::RenderImage>, (u32, u32)), String> {
    if png_bytes.is_empty() {
        return Err("empty PNG screenshot payload".to_string());
    }
    let decoded = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
        .map_err(|e| format!("invalid PNG screenshot: {e}"))?;
    let mut rgba = decoded.into_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return Err(format!("invalid zero-dimension screenshot ({w}x{h})"));
    }
    // gpui::RenderImage requires BGRA8 pixel order.
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let frame = image::Frame::new(rgba);
    Ok((Arc::new(gpui::RenderImage::new(vec![frame])), (w, h)))
}

fn sanitize_unit_clamp(val: f64) -> f64 {
    if val.is_finite() {
        val.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn sanitize_range_clamp(val: f64, max: f64) -> f64 {
    let safe_max = if max.is_finite() && max >= 0.0 {
        max
    } else {
        0.0
    };
    if val.is_finite() {
        val.clamp(0.0, safe_max)
    } else {
        0.0
    }
}

/// Maps a GPUI window-space `point` inside `bounds` (laid out with `ObjectFit::Contain`)
/// into browser CSS viewport coordinates `(0.0..=vp_w, 0.0..=vp_h)`.
pub fn map_point_contain(
    point: Point<Pixels>,
    bounds: Bounds<Pixels>,
    image_size: (u32, u32),
    viewport_size: (u32, u32),
) -> (f64, f64) {
    let raw_bw = f32::from(bounds.size.width);
    let raw_bh = f32::from(bounds.size.height);
    let bw = if raw_bw.is_finite() { raw_bw.max(1.0) } else { 1.0 };
    let bh = if raw_bh.is_finite() { raw_bh.max(1.0) } else { 1.0 };
    let ox = {
        let v = f32::from(bounds.origin.x);
        if v.is_finite() { v } else { 0.0 }
    };
    let oy = {
        let v = f32::from(bounds.origin.y);
        if v.is_finite() { v } else { 0.0 }
    };
    let img_w = (image_size.0.max(1)) as f32;
    let img_h = (image_size.1.max(1)) as f32;
    let vp_w = f64::from(viewport_size.0.max(1));
    let vp_h = f64::from(viewport_size.1.max(1));

    let img_aspect = img_w / img_h;
    let vp_aspect = bw / bh;
    let (img_x, img_y, draw_w, draw_h) = if vp_aspect > img_aspect {
        let w = bh * img_aspect;
        ((bw - w) * 0.5, 0.0, w, bh)
    } else {
        let h = bw / img_aspect;
        (0.0, (bh - h) * 0.5, bw, h)
    };

    let px_x = f32::from(point.x);
    let px_y = f32::from(point.y);
    let nx = if px_x.is_finite() {
        let rel_x = f64::from(px_x) - f64::from(ox) - f64::from(img_x);
        sanitize_unit_clamp(rel_x / f64::from(draw_w.max(1.0)))
    } else {
        0.0
    };
    let ny = if px_y.is_finite() {
        let rel_y = f64::from(px_y) - f64::from(oy) - f64::from(img_y);
        sanitize_unit_clamp(rel_y / f64::from(draw_h.max(1.0)))
    } else {
        0.0
    };
    (
        sanitize_range_clamp(nx * vp_w, vp_w),
        sanitize_range_clamp(ny * vp_h, vp_h),
    )
}

fn gpui_modifiers_to_cdp(m: Modifiers) -> u8 {
    let mut bits = 0u8;
    if m.alt {
        bits |= 1;
    }
    if m.control {
        bits |= 2;
    }
    if m.platform {
        bits |= 4;
    }
    if m.shift {
        bits |= 8;
    }
    bits
}

fn gpui_button_to_pointer(btn: MouseButton) -> Option<PointerButton> {
    match btn {
        MouseButton::Left => Some(PointerButton::Left),
        MouseButton::Middle => Some(PointerButton::Middle),
        MouseButton::Right => Some(PointerButton::Right),
        _ => None,
    }
}

/// Normalizes a GPUI keystroke (where GPUI uses lowercase names like `"enter"`, `"up"`,
/// `"backspace"`, `"space"`) into a canonical W3C/CDP [`KeyInputEvent`] with accurate `key`,
/// `code`, `text`, `unmodified_text`, `windows_virtual_key_code`, and `native_virtual_key_code`.
pub(crate) fn build_cdp_key_input_event(
    kind: KeyEventKind,
    gpui_key: &str,
    code_override: Option<String>,
    text_override: Option<String>,
    vk_override: Option<u32>,
    modifiers: u8,
) -> KeyInputEvent {
    let clean_text_override = text_override.filter(|s| !s.is_empty());
    let clean_code_override = code_override.filter(|s| !s.is_empty());
    match resolve_key_chord(gpui_key, modifiers) {
        Ok(spec) => {
            let (text, unmodified_text) = match kind {
                KeyEventKind::KeyUp => (None, None),
                KeyEventKind::RawKeyDown | KeyEventKind::KeyDown | KeyEventKind::Char => {
                    let effective_text = clean_text_override.or(spec.text);
                    let effective_unmod = spec
                        .unmodified_text
                        .or_else(|| effective_text.clone());
                    (effective_text, effective_unmod)
                }
            };
            let vk = vk_override.or(spec.windows_virtual_key_code);
            let code = clean_code_override.or_else(|| (!spec.code.is_empty()).then_some(spec.code));
            KeyInputEvent {
                kind,
                key: spec.key,
                code,
                text,
                unmodified_text,
                windows_virtual_key_code: vk,
                native_virtual_key_code: vk,
                modifiers: spec.modifiers,
            }
        }
        Err(_) => {
            let text = match kind {
                KeyEventKind::KeyUp => None,
                _ => clean_text_override,
            };
            let unmodified_text = text.clone();
            KeyInputEvent {
                kind,
                key: gpui_key.to_string(),
                code: clean_code_override,
                text,
                unmodified_text,
                windows_virtual_key_code: vk_override,
                native_virtual_key_code: vk_override,
                modifiers,
            }
        }
    }
}

const SCROLL_REFRESH_MIN_INTERVAL: Duration = Duration::from_millis(50);

/// Coalesces high-frequency (e.g. 120Hz trackpad) wheel deltas while a CDP `mouseWheel` RPC is
/// already in flight so at most one wheel RPC runs at a time and accumulated deltas flush cleanly
/// on completion without building a backlog.
#[derive(Debug, Default, Clone, Copy)]
struct ScrollWheelCoalescer {
    pending_dx: f64,
    pending_dy: f64,
    last_x: f64,
    last_y: f64,
    last_modifiers: u8,
    in_flight: bool,
}

impl ScrollWheelCoalescer {
    fn enqueue(
        &mut self,
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
        modifiers: u8,
    ) -> Option<(f64, f64, f64, f64, u8)> {
        let dx = if delta_x.is_finite() { delta_x } else { 0.0 };
        let dy = if delta_y.is_finite() { delta_y } else { 0.0 };
        if dx == 0.0 && dy == 0.0 {
            return None;
        }
        self.pending_dx += dx;
        self.pending_dy += dy;
        self.last_x = if x.is_finite() { x } else { 0.0 };
        self.last_y = if y.is_finite() { y } else { 0.0 };
        self.last_modifiers = modifiers;
        if self.in_flight {
            return None;
        }
        self.take_next_batch()
    }

    fn take_next_batch(&mut self) -> Option<(f64, f64, f64, f64, u8)> {
        if self.pending_dx == 0.0 && self.pending_dy == 0.0 {
            self.in_flight = false;
            return None;
        }
        let dx = std::mem::take(&mut self.pending_dx);
        let dy = std::mem::take(&mut self.pending_dy);
        self.in_flight = true;
        Some((self.last_x, self.last_y, dx, dy, self.last_modifiers))
    }

    fn finish_and_take_next(&mut self) -> Option<(f64, f64, f64, f64, u8)> {
        self.in_flight = false;
        self.take_next_batch()
    }

    /// Discards queued deltas without clearing `in_flight` so any active dispatch loop still owns
    /// the single-flight slot until it exits.
    fn clear_pending(&mut self) {
        self.pending_dx = 0.0;
        self.pending_dy = 0.0;
    }

    /// Called only when the owning dispatch loop exits on error or disable.
    fn finish_and_clear(&mut self) {
        self.pending_dx = 0.0;
        self.pending_dy = 0.0;
        self.in_flight = false;
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum SurfaceErrorOrigin {
    Navigation,
    ScreenshotCapture,
    InputDispatch,
}

/// Interactive cross-platform/headless GPUI viewport backed by an async [`BrowserSessionBackend`].
pub struct CdpViewportSurface {
    backend: Arc<dyn BrowserSessionBackend>,
    profile_id: Option<String>,
    viewport_size: (u32, u32),
    rendered_frame: Option<Arc<gpui::RenderImage>>,
    frame_pixel_size: Option<(u32, u32)>,
    frame_revision: u64,
    next_refresh_seq: u64,
    latest_applied_seq: u64,
    next_nav_seq: u64,
    latest_applied_nav_seq: u64,
    in_flight_refreshes: usize,
    in_flight_navs: usize,
    current_url: String,
    page_title: String,
    last_error: Option<String>,
    last_error_origin: Option<SurfaceErrorOrigin>,
    interactive_enabled: bool,
    auto_refresh_generation: u64,
    auto_refresh_active: bool,
    last_png_hash: Option<u64>,
    unchanged_frame_streak: u32,
    scroll_coalescer: ScrollWheelCoalescer,
    last_scroll_refresh_at: Option<Instant>,
    scroll_refresh_scheduled: bool,
    scroll_refresh_dirty: bool,
    focus_handle: FocusHandle,
    viewport_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    last_sent_viewport: (u32, u32, u32),
    last_aspect_repair_at: Option<Instant>,
    viewport_resize_generation: u64,
    tokio_handle: Option<tokio::runtime::Handle>,
    palette: TdesktopThemePalette,
    language_id: String,
    ime_preedit: Option<String>,
    ime_selected_range: Option<std::ops::Range<usize>>,
    last_ime_commit_at: Option<Instant>,
    last_pointer_down_pos: Option<Point<Pixels>>,
    direct_game_input: bool,
    last_plain_key_mods: u8,
}

impl CdpViewportSurface {
    pub fn new(backend: Arc<dyn BrowserSessionBackend>, cx: &mut Context<Self>) -> Self {
        Self::with_options(
            backend,
            None,
            (1280, 800),
            tokio::runtime::Handle::try_current().ok(),
            cx,
        )
    }

    pub fn with_options(
        backend: Arc<dyn BrowserSessionBackend>,
        profile_id: Option<String>,
        viewport_size: (u32, u32),
        tokio_handle: Option<tokio::runtime::Handle>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|this: &mut Self, cx: &mut gpui::App| {
            if let Some(prev) = this.rendered_frame.take() {
                crate::ui::drop_exclusive_image_app(cx, prev);
            }
        })
        .detach();

        Self {
            backend,
            profile_id,
            viewport_size: (viewport_size.0.max(1), viewport_size.1.max(1)),
            rendered_frame: None,
            frame_pixel_size: None,
            frame_revision: 0,
            next_refresh_seq: 0,
            latest_applied_seq: 0,
            next_nav_seq: 0,
            latest_applied_nav_seq: 0,
            in_flight_refreshes: 0,
            in_flight_navs: 0,
            current_url: String::new(),
            page_title: String::new(),
            last_error: None,
            last_error_origin: None,
            interactive_enabled: true,
            auto_refresh_generation: 0,
            auto_refresh_active: false,
            last_png_hash: None,
            unchanged_frame_streak: 0,
            scroll_coalescer: ScrollWheelCoalescer::default(),
            last_scroll_refresh_at: None,
            scroll_refresh_scheduled: false,
            scroll_refresh_dirty: false,
            focus_handle: cx.focus_handle(),
            viewport_bounds: Arc::new(Mutex::new(None)),
            last_sent_viewport: (0, 0, 0),
            last_aspect_repair_at: None,
            viewport_resize_generation: 0,
            tokio_handle,
            palette: TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3b82f6, 14, 10),
            language_id: "en".to_string(),
            ime_preedit: None,
            ime_selected_range: None,
            last_ime_commit_at: None,
            last_pointer_down_pos: None,
            direct_game_input: false,
            last_plain_key_mods: 0,
        }
    }

    pub fn is_direct_game_input(&self) -> bool {
        self.direct_game_input
    }

    pub fn set_direct_game_input(&mut self, enabled: bool) {
        self.direct_game_input = enabled;
        if enabled {
            self.ime_preedit = None;
            self.ime_selected_range = None;
            self.last_ime_commit_at = None;
            self.last_plain_key_mods = 0;
        }
    }

    pub fn set_palette(
        &mut self,
        palette: TdesktopThemePalette,
        language_id: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.palette = palette;
        self.language_id = language_id.into();
        cx.notify();
    }

    pub fn set_viewport_size(&mut self, width: u32, height: u32, cx: &mut Context<Self>) {
        self.viewport_size = (width.max(1), height.max(1));
        cx.notify();
    }

    /// Forces the next paint pass to re-sync viewport bounds and capture a fresh frame
    /// (called on view transitions such as Full View <-> Split View).
    pub fn request_repaint_resize(&mut self, cx: &mut Context<Self>) {
        self.last_sent_viewport = (0, 0, 0);
        self.last_aspect_repair_at = None;
        self.last_png_hash = None;
        self.unchanged_frame_streak = 0;
        cx.notify();
    }

    /// Synchronizes the live browser viewport (`Emulation.setDeviceMetricsOverride` / CEF resize)
    /// to match the actual GPUI layout container bounds edge-to-edge so embedded side-panel and
    /// full-view pages reflow natively without letterboxing.
    pub fn sync_bounds_and_resize(
        &mut self,
        bounds: Bounds<Pixels>,
        scale_factor: f32,
        cx: &mut Context<Self>,
    ) {
        let prev_bounds = *self.viewport_bounds.lock();
        *self.viewport_bounds.lock() = Some(bounds);
        let raw_w = f32::from(bounds.size.width);
        let raw_h = f32::from(bounds.size.height);
        if !raw_w.is_finite() || !raw_h.is_finite() || raw_w < 120.0 || raw_h < 120.0 {
            return;
        }
        let bounds_significantly_changed = prev_bounds.is_none_or(|pb| {
            (f32::from(pb.size.width) - raw_w).abs() > 2.0
                || (f32::from(pb.size.height) - raw_h).abs() > 2.0
        });
        let w = (raw_w.round() as u32).clamp(240, 4096);
        let h = (raw_h.round() as u32).clamp(200, 4096);
        let dpr = if scale_factor.is_finite() {
            scale_factor.clamp(1.0, 2.0)
        } else {
            1.0
        };
        let scale_q = (dpr * 100.0).round() as u32;
        let is_aspect_repair = if (w, h, scale_q) == self.last_sent_viewport {
            let drifted = self.rendered_frame.is_some() && !self.frame_matches_bounds_aspect();
            let cooled_down = self
                .last_aspect_repair_at
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(450));
            if drifted && cooled_down {
                self.last_aspect_repair_at = Some(Instant::now());
                true
            } else {
                return;
            }
        } else {
            self.last_aspect_repair_at = None;
            false
        };
        let (prev_w, prev_h, _) = self.last_sent_viewport;
        let is_initial_or_large_jump = is_aspect_repair
            || prev_w == 0
            || prev_h == 0
            || w.abs_diff(prev_w) >= 120
            || h.abs_diff(prev_h) >= 120;
        self.last_sent_viewport = (w, h, scale_q);
        if bounds_significantly_changed {
            cx.notify();
        }
        self.viewport_resize_generation = self.viewport_resize_generation.wrapping_add(1);
        let gen_id = self.viewport_resize_generation;
        let backend = Arc::clone(&self.backend);
        let handle = resolve_tokio_handle(self.tokio_handle.as_ref());

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !is_initial_or_large_jump {
                app.background_executor()
                    .timer(Duration::from_millis(45))
                    .await;
                let still_current = weak
                    .update(app, |this, _| this.viewport_resize_generation == gen_id)
                    .unwrap_or(false);
                if !still_current {
                    return;
                }
            }
            let res = run_on_tokio(&handle, async move {
                backend.set_viewport(w, h, f64::from(dpr)).await
            })
            .await;
            if matches!(res, Ok(Ok(true))) {
                let _ = weak.update(app, |this, scx| {
                    if this.viewport_resize_generation != gen_id {
                        return;
                    }
                    this.viewport_size = (w, h);
                    this.last_png_hash = None;
                    this.unchanged_frame_streak = 0;
                    this.refresh_frame(scx);
                });
            } else {
                // Allow a subsequent paint to retry if the backend resize was rejected or failed.
                let _ = weak.update(app, |this, _| {
                    if this.viewport_resize_generation == gen_id {
                        this.last_sent_viewport = (0, 0, 0);
                    }
                });
            }
        })
        .detach();
    }

    /// Returns `true` when the latest captured frame's aspect ratio matches the current container
    /// bounds (the steady state after dynamic viewport resize), allowing zero-seam `ObjectFit::Fill`.
    pub fn frame_matches_bounds_aspect(&self) -> bool {
        let Some((fw, fh)) = self.frame_pixel_size else {
            return false;
        };
        if fw == 0 || fh == 0 {
            return false;
        }
        let Some(bounds) = *self.viewport_bounds.lock() else {
            return false;
        };
        let bw = f32::from(bounds.size.width);
        let bh = f32::from(bounds.size.height);
        if !bw.is_finite() || !bh.is_finite() || bw < 120.0 || bh < 120.0 {
            return false;
        }
        let img_aspect = fw as f32 / fh as f32;
        let box_aspect = bw / bh;
        (img_aspect - box_aspect).abs() / box_aspect.max(0.01) <= 0.06
    }

    pub fn set_viewport_bounds_for_test(&self, bounds: Option<Bounds<Pixels>>) {
        *self.viewport_bounds.lock() = bounds;
    }

    pub fn viewport_bounds(&self) -> Option<Bounds<Pixels>> {
        *self.viewport_bounds.lock()
    }

    pub fn last_frame_revision(&self) -> u64 {
        self.frame_revision
    }

    pub fn has_rendered_frame(&self) -> bool {
        self.rendered_frame.is_some()
    }

    pub fn viewport_size(&self) -> (u32, u32) {
        self.viewport_size
    }

    pub fn frame_pixel_size(&self) -> Option<(u32, u32)> {
        self.frame_pixel_size
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn clear_error(&mut self, cx: &mut Context<Self>) {
        if self.last_error.is_some() || self.last_error_origin.is_some() {
            self.last_error = None;
            self.last_error_origin = None;
            cx.notify();
        }
    }

    pub fn is_refreshing(&self) -> bool {
        self.in_flight_refreshes > 0
    }

    pub fn is_navigating(&self) -> bool {
        self.in_flight_navs > 0
    }

    pub fn backend(&self) -> &Arc<dyn BrowserSessionBackend> {
        &self.backend
    }

    pub fn current_url(&self) -> &str {
        &self.current_url
    }

    pub fn page_title(&self) -> &str {
        &self.page_title
    }

    pub fn profile_id(&self) -> Option<&str> {
        self.profile_id.as_deref()
    }

    pub fn rendered_image(&self) -> Option<&Arc<gpui::RenderImage>> {
        self.rendered_frame.as_ref()
    }

    pub fn is_interactive_enabled(&self) -> bool {
        self.interactive_enabled
    }

    pub fn set_interactive_enabled(&mut self, enabled: bool) {
        self.interactive_enabled = enabled;
        if !enabled {
            self.scroll_coalescer.clear_pending();
            self.scroll_refresh_dirty = false;
            self.ime_preedit = None;
            self.ime_selected_range = None;
            self.last_ime_commit_at = None;
        }
    }

    fn maybe_flush_dirty_scroll_refresh(&mut self, cx: &mut Context<Self>) {
        if self.in_flight_refreshes == 0
            && self.in_flight_navs == 0
            && self.scroll_refresh_dirty
        {
            self.scroll_refresh_dirty = false;
            self.schedule_scroll_frame_refresh(cx);
        }
    }

    fn apply_frame_outcome(
        &mut self,
        decoded: Result<(Arc<gpui::RenderImage>, (u32, u32)), String>,
        err_origin: SurfaceErrorOrigin,
        preserve_nav_error: bool,
        cx: &mut Context<Self>,
    ) {
        match decoded {
            Ok((render_img, dims)) => {
                if let Some(prev) = self.rendered_frame.replace(render_img) {
                    crate::ui::drop_exclusive_image_app(cx, prev);
                }
                self.frame_pixel_size = Some(dims);
                self.frame_revision = self.frame_revision.saturating_add(1);
                if !(preserve_nav_error
                    && self.last_error_origin == Some(SurfaceErrorOrigin::Navigation))
                {
                    self.last_error = None;
                    self.last_error_origin = None;
                }
            }
            Err(err_msg) => {
                if !(preserve_nav_error
                    && self.last_error_origin == Some(SurfaceErrorOrigin::Navigation))
                {
                    self.last_error = Some(err_msg);
                    self.last_error_origin = Some(err_origin);
                }
            }
        }
    }

    fn apply_refresh_frame(
        &mut self,
        seq: u64,
        spawn_nav_seq: u64,
        nav_in_flight_at_spawn: bool,
        meta: Option<(Option<String>, Option<String>)>,
        decoded: Result<(Arc<gpui::RenderImage>, (u32, u32)), String>,
        cx: &mut Context<Self>,
    ) {
        self.in_flight_refreshes = self.in_flight_refreshes.saturating_sub(1);
        if seq < self.latest_applied_seq || self.latest_applied_nav_seq > spawn_nav_seq {
            self.maybe_flush_dirty_scroll_refresh(cx);
            cx.notify();
            return;
        }
        self.latest_applied_seq = seq;
        if !nav_in_flight_at_spawn
            && self.in_flight_navs == 0
            && spawn_nav_seq == self.next_nav_seq
        {
            if let Some((url_opt, title_opt)) = meta {
                if let Some(url) = url_opt {
                    self.current_url = url;
                }
                if let Some(title) = title_opt {
                    self.page_title = title;
                }
            }
        }
        self.apply_frame_outcome(decoded, SurfaceErrorOrigin::ScreenshotCapture, true, cx);
        self.maybe_flush_dirty_scroll_refresh(cx);
        cx.notify();
    }

    fn apply_nav_frame(
        &mut self,
        nav_seq: u64,
        nav_meta: Option<(Option<String>, Option<String>)>,
        decoded: Result<(Arc<gpui::RenderImage>, (u32, u32)), String>,
        err_origin: SurfaceErrorOrigin,
        cx: &mut Context<Self>,
    ) {
        self.in_flight_navs = self.in_flight_navs.saturating_sub(1);
        self.in_flight_refreshes = self.in_flight_refreshes.saturating_sub(1);
        if nav_seq < self.latest_applied_nav_seq {
            cx.notify();
            return;
        }
        self.latest_applied_nav_seq = nav_seq;
        // Advance the screenshot frame horizon past any pre-nav refresh_frame
        // spawned while this navigation was still settling.
        self.next_refresh_seq = self.next_refresh_seq.saturating_add(1);
        self.latest_applied_seq = self.next_refresh_seq;
        if let Some((url_opt, title_opt)) = nav_meta {
            if let Some(url) = url_opt {
                self.current_url = url;
            }
            if let Some(title) = title_opt {
                self.page_title = title;
            }
        }
        self.apply_frame_outcome(decoded, err_origin, false, cx);
        cx.notify();
    }

    pub fn refresh_frame(&mut self, cx: &mut Context<Self>) {
        self.unchanged_frame_streak = 0;
        self.refresh_frame_inner(false, cx);
    }

    fn refresh_frame_auto(&mut self, cx: &mut Context<Self>) {
        self.refresh_frame_inner(true, cx);
    }

    fn refresh_frame_inner(&mut self, skip_if_unchanged: bool, cx: &mut Context<Self>) {
        self.next_refresh_seq = self.next_refresh_seq.saturating_add(1);
        let seq = self.next_refresh_seq;
        let spawn_nav_seq = self.next_nav_seq;
        let nav_in_flight_at_spawn = self.in_flight_navs > 0;
        let prev_png_hash = if skip_if_unchanged {
            self.last_png_hash
        } else {
            None
        };
        self.in_flight_refreshes = self.in_flight_refreshes.saturating_add(1);

        let backend = Arc::clone(&self.backend);
        let handle = resolve_tokio_handle(self.tokio_handle.as_ref());

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let fetch_res = run_on_tokio(&handle, async move {
                let png_res = backend
                    .capture_screenshot()
                    .await
                    .map_err(|e| e.to_string());
                let url_opt = backend
                    .current_url()
                    .await
                    .ok()
                    .map(|u| u.trim().to_string())
                    .filter(|u| !u.is_empty());
                let title_opt = backend
                    .page_title()
                    .await
                    .ok()
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty());
                (url_opt, title_opt, png_res)
            })
            .await;

            match fetch_res {
                Ok((url_opt, title_opt, Ok(bytes))) => {
                    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
                    for &b in &bytes {
                        h ^= u64::from(b);
                        h = h.wrapping_mul(0x0000_0100_0000_01b3);
                    }
                    if skip_if_unchanged && prev_png_hash == Some(h) {
                        let _ = weak.update(app, |this, cx| {
                            this.in_flight_refreshes = this.in_flight_refreshes.saturating_sub(1);
                            this.unchanged_frame_streak =
                                this.unchanged_frame_streak.saturating_add(1);
                            let mut meta_changed = false;
                            if !nav_in_flight_at_spawn
                                && this.in_flight_navs == 0
                                && spawn_nav_seq == this.next_nav_seq
                            {
                                if let Some(url) = url_opt {
                                    let is_blank = url.trim().eq_ignore_ascii_case("about:blank");
                                    if !is_blank && this.current_url != url {
                                        this.current_url = url;
                                        meta_changed = true;
                                    }
                                }
                                if let Some(title) = title_opt {
                                    let is_blank = title.trim().eq_ignore_ascii_case("about:blank");
                                    if !is_blank && this.page_title != title {
                                        this.page_title = title;
                                        meta_changed = true;
                                    }
                                }
                            }
                            if meta_changed {
                                this.unchanged_frame_streak = 0;
                                cx.notify();
                            }
                            this.maybe_flush_dirty_scroll_refresh(cx);
                        });
                        return;
                    }
                    let dec = app
                        .background_executor()
                        .spawn(async move { decode_png_to_render_image(&bytes) })
                        .await;
                    let _ = weak.update(app, |this, cx| {
                        this.last_png_hash = Some(h);
                        this.unchanged_frame_streak = 0;
                        this.apply_refresh_frame(
                            seq,
                            spawn_nav_seq,
                            nav_in_flight_at_spawn,
                            Some((url_opt, title_opt)),
                            dec,
                            cx,
                        );
                    });
                }
                Ok((url_opt, title_opt, Err(err))) => {
                    let _ = weak.update(app, |this, cx| {
                        this.apply_refresh_frame(
                            seq,
                            spawn_nav_seq,
                            nav_in_flight_at_spawn,
                            Some((url_opt, title_opt)),
                            Err(err),
                            cx,
                        );
                    });
                }
                Err(err) => {
                    let _ = weak.update(app, |this, cx| {
                        this.apply_refresh_frame(
                            seq,
                            spawn_nav_seq,
                            nav_in_flight_at_spawn,
                            None,
                            Err(err),
                            cx,
                        );
                    });
                }
            }
        })
        .detach();
    }

    pub fn navigate_and_refresh(&mut self, url: impl Into<String>, cx: &mut Context<Self>) {
        self.last_png_hash = None;
        self.unchanged_frame_streak = 0;
        self.scroll_coalescer.clear_pending();
        self.scroll_refresh_dirty = false;
        let target_url = url.into();
        self.next_nav_seq = self.next_nav_seq.saturating_add(1);
        let nav_seq = self.next_nav_seq;
        self.in_flight_navs = self.in_flight_navs.saturating_add(1);
        self.in_flight_refreshes = self.in_flight_refreshes.saturating_add(1);
        self.last_error = None;
        self.last_error_origin = None;

        let backend = Arc::clone(&self.backend);
        let handle = resolve_tokio_handle(self.tokio_handle.as_ref());

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let nav_and_png = run_on_tokio(&handle, async move {
                match backend.navigate(&target_url).await {
                    Ok(nav) => {
                        let png_res = backend
                            .capture_screenshot()
                            .await
                            .map_err(|e| e.to_string());
                        let final_url = backend
                            .current_url()
                            .await
                            .ok()
                            .map(|u| u.trim().to_string())
                            .filter(|u| !u.is_empty())
                            .or_else(|| (!nav.url.trim().is_empty()).then_some(nav.url));
                        let title = backend
                            .page_title()
                            .await
                            .ok()
                            .map(|t| t.trim().to_string())
                            .filter(|t| !t.is_empty())
                            .or_else(|| (!nav.title.trim().is_empty()).then_some(nav.title));
                        Ok((final_url, title, png_res))
                    }
                    Err(e) => {
                        let err = e.to_string();
                        let cur_url = backend
                            .current_url()
                            .await
                            .ok()
                            .map(|u| u.trim().to_string())
                            .filter(|u| !u.is_empty());
                        let cur_title = backend
                            .page_title()
                            .await
                            .ok()
                            .map(|t| t.trim().to_string())
                            .filter(|t| !t.is_empty());
                        Err((err, cur_url, cur_title))
                    }
                }
            })
            .await;

            match nav_and_png {
                Ok(Ok((final_url, title, Ok(bytes)))) => {
                    let decoded = app
                        .background_executor()
                        .spawn(async move { decode_png_to_render_image(&bytes) })
                        .await;
                    let _ = weak.update(app, |this, cx| {
                        this.apply_nav_frame(
                            nav_seq,
                            Some((final_url, title)),
                            decoded,
                            SurfaceErrorOrigin::ScreenshotCapture,
                            cx,
                        );
                    });
                }
                Ok(Ok((final_url, title, Err(png_err)))) => {
                    let _ = weak.update(app, |this, cx| {
                        this.apply_nav_frame(
                            nav_seq,
                            Some((final_url, title)),
                            Err(png_err),
                            SurfaceErrorOrigin::ScreenshotCapture,
                            cx,
                        );
                    });
                }
                Ok(Err((err, cur_url, cur_title))) => {
                    let _ = weak.update(app, |this, cx| {
                        this.apply_nav_frame(
                            nav_seq,
                            Some((cur_url, cur_title)),
                            Err(err),
                            SurfaceErrorOrigin::Navigation,
                            cx,
                        );
                    });
                }
                Err(task_err) => {
                    let _ = weak.update(app, |this, cx| {
                        this.apply_nav_frame(
                            nav_seq,
                            None,
                            Err(task_err),
                            SurfaceErrorOrigin::Navigation,
                            cx,
                        );
                    });
                }
            }
        })
        .detach();
    }

    pub fn go_back_and_refresh(&mut self, cx: &mut Context<Self>) {
        self.run_history_op_and_refresh(HistoryNavOp::Back, cx);
    }

    pub fn go_forward_and_refresh(&mut self, cx: &mut Context<Self>) {
        self.run_history_op_and_refresh(HistoryNavOp::Forward, cx);
    }

    pub fn reload_and_refresh(&mut self, cx: &mut Context<Self>) {
        self.run_history_op_and_refresh(HistoryNavOp::Reload, cx);
    }

    fn run_history_op_and_refresh(&mut self, op: HistoryNavOp, cx: &mut Context<Self>) {
        self.scroll_coalescer.clear_pending();
        self.scroll_refresh_dirty = false;
        self.next_nav_seq = self.next_nav_seq.saturating_add(1);
        let nav_seq = self.next_nav_seq;
        self.in_flight_navs = self.in_flight_navs.saturating_add(1);
        self.in_flight_refreshes = self.in_flight_refreshes.saturating_add(1);
        self.last_error = None;
        self.last_error_origin = None;

        let backend = Arc::clone(&self.backend);
        let handle = resolve_tokio_handle(self.tokio_handle.as_ref());

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let op_res = run_on_tokio(&handle, async move {
                let op_result = match op {
                    HistoryNavOp::Back => backend.go_back().await,
                    HistoryNavOp::Forward => backend.go_forward().await,
                    HistoryNavOp::Reload => backend.reload().await,
                };
                match op_result {
                    Ok(()) => {
                        let png_res = backend
                            .capture_screenshot()
                            .await
                            .map_err(|e| e.to_string());
                        let url = backend
                            .current_url()
                            .await
                            .ok()
                            .map(|u| u.trim().to_string())
                            .filter(|u| !u.is_empty());
                        let title = backend
                            .page_title()
                            .await
                            .ok()
                            .map(|t| t.trim().to_string())
                            .filter(|t| !t.is_empty());
                        Ok((url, title, png_res))
                    }
                    Err(e) => {
                        let err = e.to_string();
                        let cur_url = backend
                            .current_url()
                            .await
                            .ok()
                            .map(|u| u.trim().to_string())
                            .filter(|u| !u.is_empty());
                        let cur_title = backend
                            .page_title()
                            .await
                            .ok()
                            .map(|t| t.trim().to_string())
                            .filter(|t| !t.is_empty());
                        Err((err, cur_url, cur_title))
                    }
                }
            })
            .await;

            match op_res {
                Ok(Ok((url, title, Ok(bytes)))) => {
                    let decoded = app
                        .background_executor()
                        .spawn(async move { decode_png_to_render_image(&bytes) })
                        .await;
                    let _ = weak.update(app, |this, cx| {
                        this.apply_nav_frame(
                            nav_seq,
                            Some((url, title)),
                            decoded,
                            SurfaceErrorOrigin::ScreenshotCapture,
                            cx,
                        );
                    });
                }
                Ok(Ok((url, title, Err(png_err)))) => {
                    let _ = weak.update(app, |this, cx| {
                        this.apply_nav_frame(
                            nav_seq,
                            Some((url, title)),
                            Err(png_err),
                            SurfaceErrorOrigin::ScreenshotCapture,
                            cx,
                        );
                    });
                }
                Ok(Err((err, cur_url, cur_title))) => {
                    let _ = weak.update(app, |this, cx| {
                        this.apply_nav_frame(
                            nav_seq,
                            Some((cur_url, cur_title)),
                            Err(err),
                            SurfaceErrorOrigin::Navigation,
                            cx,
                        );
                    });
                }
                Err(task_err) => {
                    let _ = weak.update(app, |this, cx| {
                        this.apply_nav_frame(
                            nav_seq,
                            None,
                            Err(task_err),
                            SurfaceErrorOrigin::Navigation,
                            cx,
                        );
                    });
                }
            }
        })
        .detach();
    }

    fn set_input_error(&mut self, err: String, cx: &mut Context<Self>) {
        self.last_error = Some(err);
        self.last_error_origin = Some(SurfaceErrorOrigin::InputDispatch);
        cx.notify();
    }

    pub fn handle_click(
        &mut self,
        x: f64,
        y: f64,
        button: PointerButton,
        click_count: u8,
        modifiers: u8,
        cx: &mut Context<Self>,
    ) {
        if !self.interactive_enabled {
            return;
        }
        let backend = Arc::clone(&self.backend);
        let handle = resolve_tokio_handle(self.tokio_handle.as_ref());
        let clicks = click_count.max(1);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                backend
                    .dispatch_pointer_event(PointerInputEvent {
                        kind: PointerEventKind::Down,
                        x,
                        y,
                        button,
                        click_count: clicks,
                        delta_x: 0.0,
                        delta_y: 0.0,
                        modifiers,
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                backend
                    .dispatch_pointer_event(PointerInputEvent {
                        kind: PointerEventKind::Up,
                        x,
                        y,
                        button,
                        click_count: clicks,
                        delta_x: 0.0,
                        delta_y: 0.0,
                        modifiers,
                    })
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;

            if let Ok(Err(err)) | Err(err) = res {
                let _ = weak.update(app, |this, cx| {
                    this.set_input_error(err, cx);
                });
            } else {
                let _ = weak.update(app, |this, cx| {
                    this.refresh_frame(cx);
                });
            }
        })
        .detach();
    }

    pub fn handle_mouse_move(
        &mut self,
        x: f64,
        y: f64,
        button: PointerButton,
        modifiers: u8,
        cx: &mut Context<Self>,
    ) {
        if !self.interactive_enabled {
            return;
        }
        let backend = Arc::clone(&self.backend);
        let handle = resolve_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                backend
                    .dispatch_pointer_event(PointerInputEvent {
                        kind: PointerEventKind::Move,
                        x,
                        y,
                        button,
                        click_count: 0,
                        delta_x: 0.0,
                        delta_y: 0.0,
                        modifiers,
                    })
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;
            if let Ok(Err(err)) | Err(err) = res {
                let _ = weak.update(app, |this, cx| {
                    this.set_input_error(err, cx);
                });
            }
        })
        .detach();
    }

    fn schedule_scroll_frame_refresh(&mut self, cx: &mut Context<Self>) {
        if self.in_flight_navs > 0 {
            self.scroll_refresh_dirty = false;
            return;
        }
        self.unchanged_frame_streak = 0;
        if self.is_refreshing() {
            self.scroll_refresh_dirty = true;
            return;
        }
        let elapsed_opt = self.last_scroll_refresh_at.map(|t| t.elapsed());
        if elapsed_opt.is_none_or(|e| e >= SCROLL_REFRESH_MIN_INTERVAL) {
            self.last_scroll_refresh_at = Some(Instant::now());
            self.scroll_refresh_dirty = false;
            self.refresh_frame(cx);
            return;
        }
        if self.scroll_refresh_scheduled {
            return;
        }
        let wait = SCROLL_REFRESH_MIN_INTERVAL
            .saturating_sub(elapsed_opt.unwrap_or(Duration::ZERO))
            .max(Duration::from_millis(1));
        self.scroll_refresh_scheduled = true;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            app.background_executor().timer(wait).await;
            let _ = weak.update(app, |this, scx| {
                this.scroll_refresh_scheduled = false;
                if this.in_flight_navs > 0 {
                    this.scroll_refresh_dirty = false;
                    return;
                }
                if this.is_refreshing() {
                    this.scroll_refresh_dirty = true;
                } else {
                    this.last_scroll_refresh_at = Some(Instant::now());
                    this.scroll_refresh_dirty = false;
                    this.refresh_frame(scx);
                }
            });
        })
        .detach();
    }

    fn dispatch_scroll_loop(
        &mut self,
        initial_batch: (f64, f64, f64, f64, u8),
        cx: &mut Context<Self>,
    ) {
        let backend = Arc::clone(&self.backend);
        let handle = resolve_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mut current = initial_batch;
            loop {
                let (x, y, delta_x, delta_y, modifiers) = current;
                let backend_step = Arc::clone(&backend);
                let res = run_on_tokio(&handle, async move {
                    backend_step
                        .dispatch_pointer_event(PointerInputEvent {
                            kind: PointerEventKind::Wheel,
                            x,
                            y,
                            button: PointerButton::None,
                            click_count: 0,
                            delta_x,
                            delta_y,
                            modifiers,
                        })
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;
                if let Ok(Err(err)) | Err(err) = res {
                    let _ = weak.update(app, |this, cx| {
                        this.scroll_coalescer.finish_and_clear();
                        this.set_input_error(err, cx);
                    });
                    break;
                }
                let next = weak
                    .update(app, |this, cx| {
                        if !this.interactive_enabled {
                            this.scroll_coalescer.finish_and_clear();
                            return None;
                        }
                        this.schedule_scroll_frame_refresh(cx);
                        this.scroll_coalescer.finish_and_take_next()
                    })
                    .ok()
                    .flatten();
                let Some(next_batch) = next else {
                    break;
                };
                current = next_batch;
            }
        })
        .detach();
    }

    pub fn handle_scroll(
        &mut self,
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
        modifiers: u8,
        cx: &mut Context<Self>,
    ) {
        if !self.interactive_enabled {
            return;
        }
        if let Some(batch) =
            self.scroll_coalescer
                .enqueue(x, y, delta_x, delta_y, modifiers)
        {
            self.dispatch_scroll_loop(batch, cx);
        }
    }

    pub fn handle_key_down(
        &mut self,
        key: impl Into<String>,
        code: Option<String>,
        text: Option<String>,
        windows_virtual_key_code: Option<u32>,
        modifiers: u8,
        cx: &mut Context<Self>,
    ) {
        if !self.interactive_enabled {
            return;
        }
        self.unchanged_frame_streak = 0;
        let key_str = key.into();
        let event = build_cdp_key_input_event(
            KeyEventKind::KeyDown,
            &key_str,
            code,
            text,
            windows_virtual_key_code,
            modifiers,
        );
        let backend = Arc::clone(&self.backend);
        let handle = resolve_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                backend
                    .dispatch_key_event(event)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;
            if let Ok(Err(err)) | Err(err) = res {
                let _ = weak.update(app, |this, cx| {
                    this.set_input_error(err, cx);
                });
            } else {
                let _ = weak.update(app, |this, cx| {
                    if !this.is_refreshing() {
                        this.refresh_frame(cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn handle_key_up(
        &mut self,
        key: impl Into<String>,
        code: Option<String>,
        windows_virtual_key_code: Option<u32>,
        modifiers: u8,
        cx: &mut Context<Self>,
    ) {
        if !self.interactive_enabled {
            return;
        }
        let key_str = key.into();
        let event = build_cdp_key_input_event(
            KeyEventKind::KeyUp,
            &key_str,
            code,
            None,
            windows_virtual_key_code,
            modifiers,
        );
        let backend = Arc::clone(&self.backend);
        let handle = resolve_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                backend
                    .dispatch_key_event(event)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;
            if let Ok(Err(err)) | Err(err) = res {
                let _ = weak.update(app, |this, cx| {
                    this.set_input_error(err, cx);
                });
            }
        })
        .detach();
    }

    pub fn send_text_input(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        if !self.interactive_enabled {
            return;
        }
        let text_str = text.into();
        if text_str.is_empty() {
            return;
        }
        let backend = Arc::clone(&self.backend);
        let handle = resolve_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                let unmod = text_str.clone();
                backend
                    .dispatch_key_event(KeyInputEvent {
                        kind: KeyEventKind::Char,
                        key: "Unidentified".to_string(),
                        code: None,
                        text: Some(text_str),
                        unmodified_text: Some(unmod),
                        windows_virtual_key_code: None,
                        native_virtual_key_code: None,
                        modifiers: 0,
                    })
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;
            if let Ok(Err(err)) | Err(err) = res {
                let _ = weak.update(app, |this, cx| {
                    this.set_input_error(err, cx);
                });
            } else {
                let _ = weak.update(app, |this, cx| {
                    this.refresh_frame(cx);
                });
            }
        })
        .detach();
    }

    /// Immediately applies an externally captured BGRA8 `RenderImage` (for example from a
    /// live `BrowserAutomationEvent::FrameUpdated`) so side-panel and full-view surfaces
    /// display the latest bot frame on Frame 1 without waiting for a redundant capture.
    pub fn apply_external_frame(
        &mut self,
        render_img: Arc<gpui::RenderImage>,
        dims: (u32, u32),
        url: Option<String>,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(u) = url.filter(|s| !s.trim().is_empty()) {
            self.current_url = u;
        }
        if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
            self.page_title = t;
        }
        self.last_png_hash = None;
        self.unchanged_frame_streak = 0;
        self.apply_frame_outcome(Ok((render_img, dims)), SurfaceErrorOrigin::ScreenshotCapture, false, cx);
        cx.notify();
    }

    pub fn is_auto_refresh_active(&self) -> bool {
        self.auto_refresh_active
    }

    pub fn ensure_auto_refresh(&mut self, interval: Duration, cx: &mut Context<Self>) {
        if !self.auto_refresh_active {
            self.start_auto_refresh(interval, cx);
        }
    }

    pub fn start_auto_refresh(&mut self, interval: Duration, cx: &mut Context<Self>) {
        let clamped = interval.max(Duration::from_millis(16));
        self.auto_refresh_generation = self.auto_refresh_generation.wrapping_add(1);
        self.auto_refresh_active = true;
        self.unchanged_frame_streak = 0;
        let generation = self.auto_refresh_generation;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mut next_delay = clamped;
            loop {
                app.background_executor().timer(next_delay).await;
                let outcome = weak
                    .update(app, |this, cx| {
                        if this.auto_refresh_generation != generation {
                            return None;
                        }
                        if !this.is_refreshing() {
                            this.refresh_frame_auto(cx);
                        }
                        let multiplier = if this.unchanged_frame_streak >= 6 {
                            5
                        } else if this.unchanged_frame_streak >= 3 {
                            2
                        } else {
                            1
                        };
                        let scaled = clamped
                            .saturating_mul(multiplier)
                            .min(Duration::from_secs(5).max(clamped));
                        Some(scaled)
                    })
                    .ok()
                    .flatten();
                let Some(delay) = outcome else {
                    break;
                };
                next_delay = delay;
            }
        })
        .detach();
    }

    pub fn stop_auto_refresh(&mut self) {
        self.auto_refresh_generation = self.auto_refresh_generation.wrapping_add(1);
        self.auto_refresh_active = false;
    }

    pub fn map_window_point_to_viewport(&self, point: Point<Pixels>) -> (f64, f64) {
        let bounds_opt = *self.viewport_bounds.lock();
        if let Some(bounds) = bounds_opt {
            let img_dims = self.frame_pixel_size.unwrap_or(self.viewport_size);
            map_point_contain(point, bounds, img_dims, self.viewport_size)
        } else {
            let max_x = f64::from(self.viewport_size.0.max(1));
            let max_y = f64::from(self.viewport_size.1.max(1));
            (
                sanitize_range_clamp(f64::from(f32::from(point.x)), max_x),
                sanitize_range_clamp(f64::from(f32::from(point.y)), max_y),
            )
        }
    }

    fn dispatch_single_pointer_event(
        &mut self,
        event: PointerInputEvent,
        refresh_after: bool,
        cx: &mut Context<Self>,
    ) {
        let backend = Arc::clone(&self.backend);
        let handle = resolve_tokio_handle(self.tokio_handle.as_ref());
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_tokio(&handle, async move {
                backend
                    .dispatch_pointer_event(event)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await;
            if let Ok(Err(err)) | Err(err) = res {
                let _ = weak.update(app, |this, cx| {
                    this.set_input_error(err, cx);
                });
            } else if refresh_after {
                let _ = weak.update(app, |this, cx| {
                    this.refresh_frame(cx);
                });
            }
        })
        .detach();
    }
}

#[derive(Copy, Clone)]
enum HistoryNavOp {
    Back,
    Forward,
    Reload,
}

impl Focusable for CdpViewportSurface {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for CdpViewportSurface {
    fn text_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        _: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let pre = self.ime_preedit.as_deref().unwrap_or("");
        let mut u16_off = 0usize;
        let mut start_b = pre.len();
        let mut end_b = pre.len();
        for (b_idx, ch) in pre.char_indices() {
            if u16_off >= range_utf16.start && start_b == pre.len() {
                start_b = b_idx;
            }
            if u16_off >= range_utf16.end && end_b == pre.len() {
                end_b = b_idx;
                break;
            }
            u16_off += ch.len_utf16();
        }
        end_b = end_b.max(start_b);
        Some(pre.get(start_b..end_b).unwrap_or("").to_string())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let len = self
            .ime_preedit
            .as_deref()
            .map_or(0, |s| s.encode_utf16().count());
        let range = match self.ime_selected_range.clone() {
            Some(r) => {
                let start = r.start.min(len);
                let end = r.end.min(len).max(start);
                start..end
            }
            None => len..len,
        };
        Some(UTF16Selection {
            range,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        self.ime_preedit
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| 0..s.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.ime_selected_range = None;
        if let Some(p) = self.ime_preedit.take().filter(|s| !s.is_empty()) {
            if self.interactive_enabled {
                self.last_ime_commit_at = Some(Instant::now());
                self.send_text_input(p, cx);
            }
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_composing = self.ime_preedit.take().is_some_and(|p| !p.is_empty());
        self.ime_selected_range = None;
        if !self.interactive_enabled || text.is_empty() {
            if was_composing {
                self.last_ime_commit_at = Some(Instant::now());
            }
            return;
        }
        if !was_composing
            && text.chars().count() == 1
            && text.is_ascii()
            && !text.chars().all(char::is_control)
        {
            self.last_ime_commit_at = None;
            let mods = self.last_plain_key_mods;
            self.last_plain_key_mods = 0;
            let key_name = if text == " " {
                "space".to_string()
            } else {
                text.to_string()
            };
            self.handle_key_down(key_name, None, Some(text.to_string()), None, mods, cx);
        } else {
            self.last_ime_commit_at = Some(Instant::now());
            self.last_plain_key_mods = 0;
            self.send_text_input(text.to_string(), cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<std::ops::Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if new_text.is_empty() {
            self.ime_preedit = None;
            self.ime_selected_range = None;
            self.last_ime_commit_at = Some(Instant::now());
        } else {
            let len = new_text.encode_utf16().count();
            let sel = match new_selected_range_utf16 {
                Some(r) => {
                    let start = r.start.min(len);
                    let end = r.end.min(len).max(start);
                    start..end
                }
                None => len..len,
            };
            self.ime_preedit = Some(new_text.to_string());
            self.ime_selected_range = Some(sel);
            self.last_ime_commit_at = None;
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        element_bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(
            crate::views::browser::engine_surface::clamp_browser_ime_anchor(
                self.last_pointer_down_pos,
                element_bounds,
            ),
        )
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

struct CdpSurfaceInputHandler {
    inner: ElementInputHandler<CdpViewportSurface>,
    disable_press_and_hold: bool,
}

impl CdpSurfaceInputHandler {
    fn new(
        inner: ElementInputHandler<CdpViewportSurface>,
        disable_press_and_hold: bool,
    ) -> Self {
        Self {
            inner,
            disable_press_and_hold,
        }
    }
}

impl gpui::InputHandler for CdpSurfaceInputHandler {
    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> Option<UTF16Selection> {
        self.inner
            .selected_text_range(ignore_disabled_input, window, cx)
    }

    fn marked_text_range(
        &mut self,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> Option<std::ops::Range<usize>> {
        self.inner.marked_text_range(window, cx)
    }

    fn text_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        adjusted_range: &mut Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> Option<String> {
        self.inner
            .text_for_range(range_utf16, adjusted_range, window, cx)
    }

    fn replace_text_in_range(
        &mut self,
        replacement_range: Option<std::ops::Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        self.inner
            .replace_text_in_range(replacement_range, text, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        new_selected_range: Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        self.inner.replace_and_mark_text_in_range(
            range_utf16,
            new_text,
            new_selected_range,
            window,
            cx,
        );
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut gpui::App) {
        self.inner.unmark_text(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> Option<Bounds<Pixels>> {
        self.inner.bounds_for_range(range_utf16, window, cx)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> Option<usize> {
        self.inner.character_index_for_point(point, window, cx)
    }

    fn apple_press_and_hold_enabled(&mut self) -> bool {
        !self.disable_press_and_hold
    }
}

impl Render for CdpViewportSurface {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let entity = cx.entity().clone();
        let ime_focus_handle = self.focus_handle.clone();
        let interactive_for_ime = self.interactive_enabled;
        let disable_press_and_hold = self.direct_game_input;
        let scale_factor = window.scale_factor();
        let bounds_tracker = canvas(
            |bounds, _, _| bounds,
            move |bounds, _, window, cx| {
                if interactive_for_ime {
                    window.handle_input(
                        &ime_focus_handle,
                        CdpSurfaceInputHandler::new(
                            ElementInputHandler::new(bounds, entity.clone()),
                            disable_press_and_hold,
                        ),
                        cx,
                    );
                }
                entity.update(cx, |this, scx| {
                    this.sync_bounds_and_resize(bounds, scale_factor, scx);
                });
            },
        )
        .absolute()
        .inset_0();

        let fit_mode = if self.frame_matches_bounds_aspect() {
            ObjectFit::Fill
        } else {
            ObjectFit::Contain
        };

        let content = if let Some(ref frame) = self.rendered_frame {
            img(frame.clone())
                .size_full()
                .object_fit(fit_mode)
                .into_any_element()
        } else if let Some(ref err) = self.last_error {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(px(16.0))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(pal.danger))
                        .child(format!(
                            "{}: {err}",
                            tr_str(&self.language_id, "浏览器渲染异常", "Browser viewport error")
                        )),
                )
                .into_any_element()
        } else {
            let label = if self.is_refreshing() {
                tr_str(&self.language_id, "正在加载页面…", "Loading page…")
            } else {
                tr_str(&self.language_id, "准备就绪", "Ready")
            };
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(div().text_sm().text_color(ob.text_secondary()).child(label))
                .into_any_element()
        };

        let mut root = div()
            .id("cdp-viewport-surface")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(ob.bg_canvas())
            .cursor(gpui::CursorStyle::Arrow)
            .track_focus(&self.focus_handle);

        if self.interactive_enabled {
            root = root
                .on_any_mouse_down(cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    this.last_pointer_down_pos = Some(ev.position);
                    this.focus_handle.focus(window);
                    let Some(button) = gpui_button_to_pointer(ev.button) else {
                        return;
                    };
                    let (x, y) = this.map_window_point_to_viewport(ev.position);
                    let modifiers = gpui_modifiers_to_cdp(ev.modifiers);
                    let click_count = ev.click_count.clamp(1, 255) as u8;
                    this.dispatch_single_pointer_event(
                        PointerInputEvent {
                            kind: PointerEventKind::Down,
                            x,
                            y,
                            button,
                            click_count,
                            delta_x: 0.0,
                            delta_y: 0.0,
                            modifiers,
                        },
                        false,
                        cx,
                    );
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                        let (x, y) = this.map_window_point_to_viewport(ev.position);
                        let modifiers = gpui_modifiers_to_cdp(ev.modifiers);
                        this.dispatch_single_pointer_event(
                            PointerInputEvent {
                                kind: PointerEventKind::Up,
                                x,
                                y,
                                button: PointerButton::Left,
                                click_count: ev.click_count.clamp(1, 255) as u8,
                                delta_x: 0.0,
                                delta_y: 0.0,
                                modifiers,
                            },
                            true,
                            cx,
                        );
                    }),
                )
                .on_mouse_up(
                    MouseButton::Right,
                    cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                        let (x, y) = this.map_window_point_to_viewport(ev.position);
                        let modifiers = gpui_modifiers_to_cdp(ev.modifiers);
                        this.dispatch_single_pointer_event(
                            PointerInputEvent {
                                kind: PointerEventKind::Up,
                                x,
                                y,
                                button: PointerButton::Right,
                                click_count: ev.click_count.clamp(1, 255) as u8,
                                delta_x: 0.0,
                                delta_y: 0.0,
                                modifiers,
                            },
                            true,
                            cx,
                        );
                    }),
                )
                .on_mouse_up(
                    MouseButton::Middle,
                    cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                        let (x, y) = this.map_window_point_to_viewport(ev.position);
                        let modifiers = gpui_modifiers_to_cdp(ev.modifiers);
                        this.dispatch_single_pointer_event(
                            PointerInputEvent {
                                kind: PointerEventKind::Up,
                                x,
                                y,
                                button: PointerButton::Middle,
                                click_count: ev.click_count.clamp(1, 255) as u8,
                                delta_x: 0.0,
                                delta_y: 0.0,
                                modifiers,
                            },
                            true,
                            cx,
                        );
                    }),
                )
                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                    let (x, y) = this.map_window_point_to_viewport(ev.position);
                    let button = ev
                        .pressed_button
                        .and_then(gpui_button_to_pointer)
                        .unwrap_or(PointerButton::None);
                    let modifiers = gpui_modifiers_to_cdp(ev.modifiers);
                    this.handle_mouse_move(x, y, button, modifiers, cx);
                }))
                .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                    let (x, y) = this.map_window_point_to_viewport(ev.position);
                    let (dx, dy) = match ev.delta {
                        ScrollDelta::Pixels(p) => (
                            f64::from(f32::from(p.x)),
                            f64::from(f32::from(p.y)),
                        ),
                        ScrollDelta::Lines(p) => (
                            f64::from(p.x) * 40.0,
                            f64::from(p.y) * 40.0,
                        ),
                    };
                    let modifiers = gpui_modifiers_to_cdp(ev.modifiers);
                    this.handle_scroll(x, y, -dx, -dy, modifiers, cx);
                }))
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                    let key = ev.keystroke.key.as_str();
                    let m = ev.keystroke.modifiers;
                    let primary = if cfg!(target_os = "macos") {
                        m.platform
                    } else {
                        m.control
                    };
                    if primary && !m.alt && key.eq_ignore_ascii_case("v") {
                        if let Some(clip) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            this.send_text_input(clip, cx);
                        }
                        cx.stop_propagation();
                        return;
                    }
                    if this.direct_game_input {
                        let bare = !m.platform && !m.control && !m.alt && !m.shift;
                        if (bare && matches!(key.to_ascii_lowercase().as_str(), "pageup" | "pagedown"))
                            || (primary
                                && !m.alt
                                && matches!(key.to_ascii_lowercase().as_str(), "up" | "down"))
                        {
                            return;
                        }
                    }
                    if crate::views::browser::resolve_browser_view_command(
                        key,
                        m,
                        crate::views::browser::BrowserShortcutPlatform::current(),
                    )
                    .is_some()
                    {
                        return;
                    }
                    if !this.direct_game_input
                        && crate::views::browser::engine_surface::is_plain_printable_browser_key(
                            key,
                            m,
                            ev.keystroke.key_char.as_deref(),
                        )
                    {
                        this.last_plain_key_mods = gpui_modifiers_to_cdp(m);
                        return;
                    }
                    let modifiers = gpui_modifiers_to_cdp(m);
                    let key_char = if m.platform || m.control {
                        None
                    } else {
                        ev.keystroke.key_char.clone().or_else(|| {
                            if key.eq_ignore_ascii_case("space") {
                                Some(" ".to_string())
                            } else {
                                let mut chars = key.chars();
                                match (chars.next(), chars.next()) {
                                    (Some(ch), None) if ch.is_ascii_graphic() => Some(ch.to_string()),
                                    _ => None,
                                }
                            }
                        })
                    };
                    this.last_ime_commit_at = None;
                    this.handle_key_down(
                        ev.keystroke.key.clone(),
                        None,
                        key_char,
                        None,
                        modifiers,
                        cx,
                    );
                    cx.stop_propagation();
                }))
                .on_key_up(cx.listener(|this, ev: &KeyUpEvent, _, cx| {
                    let m = ev.keystroke.modifiers;
                    if !m.platform
                        && !m.control
                        && !m.alt
                        && (this.ime_preedit.is_some()
                            || this
                                .last_ime_commit_at
                                .is_some_and(|t| t.elapsed() < Duration::from_millis(120)))
                    {
                        cx.stop_propagation();
                        return;
                    }
                    let modifiers = gpui_modifiers_to_cdp(m);
                    this.handle_key_up(ev.keystroke.key.clone(), None, None, modifiers, cx);
                    cx.stop_propagation();
                }));
        }

        root.child(content).child(bounds_tracker)
    }
}

#[cfg(test)]
mod cdp_surface_key_tests {
    use super::*;

    #[test]
    fn cdp_surface_normalizes_gpui_enter_arrows_and_editing_keys() {
        let enter_down =
            build_cdp_key_input_event(KeyEventKind::KeyDown, "enter", None, None, None, 0);
        assert_eq!(enter_down.key, "Enter");
        assert_eq!(enter_down.code.as_deref(), Some("Enter"));
        assert_eq!(enter_down.text.as_deref(), Some("\r"));
        assert_eq!(enter_down.unmodified_text.as_deref(), Some("\r"));
        assert_eq!(enter_down.windows_virtual_key_code, Some(13));
        assert_eq!(enter_down.native_virtual_key_code, Some(13));

        let enter_up =
            build_cdp_key_input_event(KeyEventKind::KeyUp, "enter", None, None, None, 0);
        assert_eq!(enter_up.key, "Enter");
        assert_eq!(enter_up.code.as_deref(), Some("Enter"));
        assert_eq!(enter_up.text, None);
        assert_eq!(enter_up.unmodified_text, None);
        assert_eq!(enter_up.windows_virtual_key_code, Some(13));

        let arrow_up =
            build_cdp_key_input_event(KeyEventKind::KeyDown, "up", None, None, None, 0);
        assert_eq!(arrow_up.key, "ArrowUp");
        assert_eq!(arrow_up.code.as_deref(), Some("ArrowUp"));
        assert_eq!(arrow_up.windows_virtual_key_code, Some(38));

        let backspace =
            build_cdp_key_input_event(KeyEventKind::KeyDown, "backspace", None, None, None, 0);
        assert_eq!(backspace.key, "Backspace");
        assert_eq!(backspace.code.as_deref(), Some("Backspace"));
        assert_eq!(backspace.windows_virtual_key_code, Some(8));

        let tab = build_cdp_key_input_event(KeyEventKind::KeyDown, "tab", None, None, None, 8);
        assert_eq!(tab.key, "Tab");
        assert_eq!(tab.code.as_deref(), Some("Tab"));
        assert_eq!(tab.windows_virtual_key_code, Some(9));
        assert_eq!(tab.modifiers, 8);

        let esc = build_cdp_key_input_event(KeyEventKind::KeyDown, "escape", None, None, None, 0);
        assert_eq!(esc.key, "Escape");
        assert_eq!(esc.windows_virtual_key_code, Some(27));

        let space = build_cdp_key_input_event(KeyEventKind::KeyDown, "space", None, None, None, 0);
        assert_eq!(space.key, " ");
        assert_eq!(space.code.as_deref(), Some("Space"));
        assert_eq!(space.text.as_deref(), Some(" "));
        assert_eq!(space.windows_virtual_key_code, Some(32));
    }

    #[test]
    fn cdp_surface_scroll_wheel_coalescer_batches_inflight_deltas() {
        let mut c = ScrollWheelCoalescer::default();
        // Zero / NaN deltas are ignored without entering in-flight state.
        assert_eq!(c.enqueue(10.0, 20.0, 0.0, 0.0, 0), None);
        assert_eq!(c.enqueue(10.0, 20.0, f64::NAN, 0.0, 0), None);

        // First wheel event dispatches immediately.
        assert_eq!(
            c.enqueue(100.0, 200.0, 0.0, 12.0, 0),
            Some((100.0, 200.0, 0.0, 12.0, 0))
        );

        // Subsequent events while in flight accumulate deltas and retain latest coords/modifiers.
        assert_eq!(c.enqueue(110.0, 210.0, 1.5, 14.0, 0), None);
        assert_eq!(c.enqueue(120.0, 220.0, 2.5, 16.0, 8), None);

        // Completion yields one coalesced hop with summed deltas and latest coords/modifiers.
        assert_eq!(
            c.finish_and_take_next(),
            Some((120.0, 220.0, 4.0, 30.0, 8))
        );

        // No further pending deltas -> exits in-flight cleanly.
        assert_eq!(c.finish_and_take_next(), None);

        // New gesture starts cleanly, and clear_pending preserves single-flight ownership.
        assert_eq!(
            c.enqueue(50.0, 60.0, 0.0, -20.0, 0),
            Some((50.0, 60.0, 0.0, -20.0, 0))
        );
        assert_eq!(c.enqueue(50.0, 60.0, 0.0, -30.0, 0), None);
        c.clear_pending();
        assert_eq!(c.enqueue(50.0, 60.0, 0.0, -5.0, 0), None);
        c.finish_and_clear();
        assert_eq!(
            c.enqueue(50.0, 60.0, 0.0, -5.0, 0),
            Some((50.0, 60.0, 0.0, -5.0, 0))
        );
    }
}


