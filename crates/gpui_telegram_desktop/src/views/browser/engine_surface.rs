//! Native BGRA8 GPUI browser surface backed by the out-of-process OpenCode CEF 156 sidecar
//! (`bot_browser::engine::CefEngineHost`).
//!
//! Renders CEF offscreen BGRA8 frames (`IOSurface` on macOS, `CpuFrame` on Linux/Windows)
//! directly into [`gpui::RenderImage`] with **zero PNG decode and zero R/B channel swap**,
//! supports OpenCode's centered Device Emulation frame, cursor mapping, full pointer/wheel/key
//! input forwarding, and renders OpenCode's Engine Status views (first-use download prompt,
//! 240px progress bar + MB readout, verifying/paused, plain-language failure + Retry, and
//! unsupported fallback).

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use bot_browser::backend::BrowserHealthState;
use bot_browser::engine::frame::FrameTransportStats;
use bot_browser::engine::{
    BgraFrame, CefEngineHost, ContextMenuCommand, CursorKind, Device, DownloadFile, DownloadState,
    EngineStatus, ExtensionMenuItem, ExtensionMenuItemKind, PageContextMenu, PasskeyRefusedInfo,
    PendingDownloadSave, PointerBtn, TabSurfaceFrame, UnsupportedVideoInfo, ENGINE_DOWNLOAD_MB,
};
use futures::channel::mpsc;
use futures::StreamExt;
use gpui::prelude::FluentBuilder;
use gpui::*;
use parking_lot::Mutex;

use crate::theme::TdesktopThemePalette;
use crate::views::app_shell::provider_reauth::open_external_url_in_system_browser;
use crate::views::app_shell::shell_stage_actions::open_path_with_os;
use crate::views::browser::openbot_browser_chrome::{openbot_browser_icon, OpenBotBrowserIcon};
use crate::views::browser::openbot_session::browser_search_url;
use crate::views::browser::workspace::resolve_browser_tokio_handle;

/// Maximum time a scheduled vsync `cx.notify()` coalesces subsequent frame arrivals before
/// falling back (handles headless tests or momentarily unmounted surfaces without stalling).
const VSYNC_NOTIFY_COALESCE_WINDOW: Duration = Duration::from_millis(100);
/// Upper bound on measured vsync render cadence indicating a >= 100 Hz (120/144/240 Hz) display.
const HIGH_REFRESH_VSYNC_MAX_INTERVAL: Duration = Duration::from_micros(10_500);
/// Lower bound ignoring synthetic sub-3ms double renders when auto-detecting high-refresh displays.
const HIGH_REFRESH_VSYNC_MIN_INTERVAL: Duration = Duration::from_micros(3_000);

#[cfg(target_os = "macos")]
fn query_os_display_refresh_fps() -> Option<u32> {
    use objc::rc::autoreleasepool;
    use objc::runtime::{Object, BOOL, YES};
    use objc::{class, msg_send, sel, sel_impl};

    autoreleasepool(|| unsafe {
        let screen: *mut Object = msg_send![class!(NSScreen), mainScreen];
        if screen.is_null() {
            return None;
        }
        let responds: BOOL =
            msg_send![screen, respondsToSelector: sel!(maximumFramesPerSecond)];
        if responds != YES {
            return None;
        }
        let fps: isize = msg_send![screen, maximumFramesPerSecond];
        if (30..=240).contains(&fps) {
            Some(fps as u32)
        } else {
            None
        }
    })
}

#[cfg(not(target_os = "macos"))]
fn query_os_display_refresh_fps() -> Option<u32> {
    None
}

/// Detects the current display refresh rate (`FABUSHI_DISPLAY_FPS` override -> OS query -> 60 Hz).
pub(crate) fn detect_display_refresh_fps() -> u32 {
    if let Ok(raw) = std::env::var("FABUSHI_DISPLAY_FPS") {
        if let Ok(parsed) = raw.trim().parse::<u32>() {
            return parsed.clamp(30, 240);
        }
    }
    query_os_display_refresh_fps()
        .unwrap_or(60)
        .clamp(30, 240)
}

/// Computes the target CEF offscreen frame rate for a surface's visibility and interaction mode.
/// Active `direct_game_input` (Swipe Feed / 3D stage) requests full display-matched refresh rate
/// (`60..=120` Hz), while hidden or passive AI-watch surfaces throttle to `15` FPS.
pub(crate) fn desired_cef_frame_rate_fps(
    visible: bool,
    interactive_enabled: bool,
    direct_game_input: bool,
    display_refresh_fps: u32,
) -> u32 {
    let display_clamped = display_refresh_fps.clamp(60, 120);
    if !visible {
        15
    } else if direct_game_input {
        display_clamped
    } else if !interactive_enabled {
        15
    } else {
        60
    }
}

/// Returns `true` while an already-scheduled vsync render notification should coalesce incoming
/// frame arrivals so we never pile multiple `cx.notify()` calls within one display vsync.
pub(crate) fn should_coalesce_vsync_notify(
    pending_notify_at: Option<Instant>,
    now: Instant,
) -> bool {
    pending_notify_at
        .is_some_and(|at| now.saturating_duration_since(at) < VSYNC_NOTIFY_COALESCE_WINDOW)
}

fn validate_bgra_frame_len(width: u32, height: u32, len: usize) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err(format!(
            "invalid zero-dimension CEF frame ({width}x{height})"
        ));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| format!("CEF BGRA frame dimensions overflow ({width}x{height})"))?;
    if len != expected {
        return Err(format!(
            "CEF BGRA buffer size mismatch: got {len}, expected {expected} ({width}x{height})"
        ));
    }
    Ok(())
}

fn bgra_bytes_to_render_image(
    width: u32,
    height: u32,
    bytes: Vec<u8>,
) -> Result<(Arc<RenderImage>, (u32, u32)), String> {
    let rgba_container = image::RgbaImage::from_raw(width, height, bytes)
        .ok_or_else(|| "failed to construct RgbaImage wrapper for BGRA8 frame".to_string())?;
    let img_frame = image::Frame::new(rgba_container);
    Ok((Arc::new(RenderImage::new(vec![img_frame])), (width, height)))
}

/// Converts an owned CEF native BGRA8 [`BgraFrame`] directly into a GPUI [`RenderImage`],
/// recycling invalid buffers back to `surface` and satisfying shared-`Arc` clones from `surface`'s
/// bounded recycled buffer pool instead of cold 8–20 MB heap allocations.
pub fn bgra_frame_into_render_image_with_surface(
    frame: BgraFrame,
    surface: Option<&TabSurfaceFrame>,
) -> Result<(Arc<RenderImage>, (u32, u32)), String> {
    let width = frame.width;
    let height = frame.height;
    if frame.bgra.is_empty() && frame.io_surface_ptr().is_some() {
        if let Some(readback) = frame.readback_bgra_pixels() {
            validate_bgra_frame_len(width, height, readback.len())?;
            return bgra_bytes_to_render_image(width, height, readback);
        }
    }
    if let Err(err) = validate_bgra_frame_len(width, height, frame.bgra.len()) {
        if let Some(sf) = surface {
            let _ = sf.recycle_frame(frame);
        }
        return Err(err);
    }
    let expected = frame.bgra.len();
    let bytes = match Arc::try_unwrap(frame.bgra) {
        Ok(vec) => vec,
        Err(shared) => {
            if let Some(sf) = surface {
                let mut buf = sf.acquire_buffer(expected);
                buf.extend_from_slice(shared.as_ref());
                buf
            } else {
                shared.as_ref().clone()
            }
        }
    };
    bgra_bytes_to_render_image(width, height, bytes)
}

/// Converts an owned CEF native BGRA8 [`BgraFrame`] directly into a GPUI [`RenderImage`].
///
/// When this caller holds the sole remaining `Arc` reference to `frame.bgra`, ownership of the
/// `Vec<u8>` is transferred via [`Arc::try_unwrap`] with **zero memcpy**; otherwise it clones once.
pub fn bgra_frame_into_render_image(
    frame: BgraFrame,
) -> Result<(Arc<RenderImage>, (u32, u32)), String> {
    bgra_frame_into_render_image_with_surface(frame, None)
}

/// Converts a CEF native BGRA8 [`BgraFrame`] directly into a GPUI [`RenderImage`] with
/// zero PNG encoding/decoding and zero channel swapping (GPUI 0.2.2 consumes BGRA8 directly).
pub fn bgra_frame_to_render_image(
    frame: &BgraFrame,
) -> Result<(Arc<RenderImage>, (u32, u32)), String> {
    if frame.bgra.is_empty() && frame.io_surface_ptr().is_some() {
        if let Some(readback) = frame.readback_bgra_pixels() {
            validate_bgra_frame_len(frame.width, frame.height, readback.len())?;
            return bgra_bytes_to_render_image(frame.width, frame.height, readback);
        }
    }
    validate_bgra_frame_len(frame.width, frame.height, frame.bgra.len())?;
    bgra_bytes_to_render_image(frame.width, frame.height, frame.bgra.as_ref().clone())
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

/// Standard width (in GPUI logical pixels) for the built-in browser page right-click context menu.
pub const CEF_PAGE_CONTEXT_MENU_WIDTH_PX: f32 = 236.0;

/// Returns `true` when `url` is a trimmed HTTP(S) URL suitable for opening in a browser tab or OS browser.
pub fn is_http_or_https_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Formats the browser context-menu "Search web for …" label with single-line collapsed preview.
pub fn format_selection_search_label(selection: &str, is_zh: bool) -> String {
    let collapsed: String = selection.split_whitespace().collect::<Vec<_>>().join(" ");
    let char_count = collapsed.chars().count();
    let preview = if char_count > 18 {
        let head: String = collapsed.chars().take(18).collect();
        format!("{head}…")
    } else {
        collapsed
    };
    if is_zh {
        format!("搜索“{preview}”")
    } else {
        format!("Search web for “{preview}”")
    }
}

/// Estimates the height (in logical pixels) of the rendered [`PageContextMenu`] card for smart
/// viewport edge flipping and clamping.
pub fn estimate_cef_context_menu_height(info: &PageContextMenu, page_url: &str) -> f32 {
    const ROW_H: f32 = 28.0;
    const DIVIDER_H: f32 = 9.0;
    let mut rows: usize = 0;
    let mut dividers: usize = 0;
    let mut has_prev_section = false;

    if info.link_url.is_some() {
        rows += 4;
        has_prev_section = true;
    }
    if info.is_image && info.src_url.is_some() {
        if has_prev_section {
            dividers += 1;
        }
        rows += 4;
        has_prev_section = true;
    }
    if info.is_editable && (!info.suggestions.is_empty() || info.misspelled_word.is_some()) {
        if has_prev_section {
            dividers += 1;
        }
        rows += info.suggestions.len().min(5) + usize::from(info.misspelled_word.is_some());
        has_prev_section = true;
    }
    if info.is_editable {
        if has_prev_section {
            dividers += 1;
        }
        rows += 5;
        has_prev_section = true;
    } else if !info.selection_text.trim().is_empty() {
        if has_prev_section {
            dividers += 1;
        }
        rows += 2;
        has_prev_section = true;
    }
    if has_prev_section {
        dividers += 1;
    }
    rows += 4; // Back, Forward, Reload, Hard reload
    if is_http_or_https_url(page_url) {
        dividers += 1;
        rows += 2; // Copy page address, Open page in system browser
    }
    for group in &info.extensions {
        if !group.items.is_empty() {
            dividers += 1;
            rows += group.items.len().min(8);
        }
    }
    12.0 + (rows as f32) * ROW_H + (dividers as f32) * DIVIDER_H
}

/// Projects CEF viewport CSS coordinates `(cef_x, cef_y)` into `CefEngineSurface`-local coordinates
/// `(left_px, top_px, max_height_px)`, mirroring `map_point_cef_surface_with_frame` and flipping /
/// clamping against `surface_size` so the context menu stays completely inside narrow split panels
/// and tall/wide viewports alike.
pub fn project_cef_context_menu_position(
    cef_x: f32,
    cef_y: f32,
    surface_size: (f32, f32),
    device: Option<&Device>,
    frame_pixel_size: Option<(u32, u32)>,
    tab_viewport_pt: Option<(f32, f32)>,
    menu_w: f32,
    menu_h: f32,
) -> (f32, f32, f32) {
    let bw = if surface_size.0.is_finite() {
        surface_size.0.max(120.0)
    } else {
        480.0
    };
    let bh = if surface_size.1.is_finite() {
        surface_size.1.max(120.0)
    } else {
        480.0
    };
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

    let nx = if cef_x.is_finite() {
        (cef_x / css_w.max(1.0)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let ny = if cef_y.is_finite() {
        (cef_y / css_h.max(1.0)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let raw_x = x_off + nx * draw_w;
    let raw_y = y_off + ny * draw_h;

    let margin = 8.0_f32;
    let max_h = (bh - 2.0 * margin).max(120.0);
    let effective_h = menu_h.min(max_h);
    let max_left = (bw - menu_w - margin).max(margin);
    let max_top = (bh - effective_h - margin).max(margin);

    let left_px = if raw_x + menu_w <= bw - margin {
        raw_x.max(margin)
    } else if raw_x - menu_w >= margin {
        (raw_x - menu_w).min(max_left)
    } else {
        raw_x.clamp(margin, max_left)
    };
    let top_px = if raw_y + effective_h <= bh - margin {
        raw_y.max(margin)
    } else if raw_y - effective_h >= margin {
        (raw_y - effective_h).min(max_top)
    } else {
        raw_y.clamp(margin, max_top)
    };
    (left_px, top_px, max_h)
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CefShortcutAction {
    Reload { hard: bool },
    Copy,
    Cut,
    Paste { plain: bool },
    SelectAll,
    Undo,
    Redo,
    BrowserChromePassthrough,
    ForwardWebKey,
    DeferToIme,
}

pub(crate) fn is_plain_printable_browser_key(
    key: &str,
    mods: Modifiers,
    key_char: Option<&str>,
) -> bool {
    if mods.platform || mods.control || mods.alt || mods.function {
        return false;
    }
    if key.eq_ignore_ascii_case("space") {
        return true;
    }
    if gpui_key_to_named(key).is_some() {
        return false;
    }
    if key.eq_ignore_ascii_case("insert")
        || (key.len() >= 2
            && (key.starts_with('f') || key.starts_with('F'))
            && key[1..].bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    key_char.map_or(true, |s| !s.is_empty() && !s.chars().all(|c| c.is_control()))
}

pub(crate) fn classify_cef_shortcut(
    key: &str,
    mods: Modifiers,
    key_char: Option<&str>,
    is_macos: bool,
) -> CefShortcutAction {
    let primary = if is_macos { mods.platform } else { mods.control };
    if (primary && !mods.alt && key.eq_ignore_ascii_case("r"))
        || (!mods.alt && !mods.control && !mods.platform && key.eq_ignore_ascii_case("f5"))
    {
        return CefShortcutAction::Reload { hard: mods.shift };
    }
    if primary && !mods.alt {
        if key.eq_ignore_ascii_case("c") && !mods.shift {
            return CefShortcutAction::Copy;
        }
        if key.eq_ignore_ascii_case("x") && !mods.shift {
            return CefShortcutAction::Cut;
        }
        if key.eq_ignore_ascii_case("v") {
            return CefShortcutAction::Paste { plain: mods.shift };
        }
        if key.eq_ignore_ascii_case("a") && !mods.shift {
            return CefShortcutAction::SelectAll;
        }
        if key.eq_ignore_ascii_case("z") {
            return if mods.shift {
                CefShortcutAction::Redo
            } else {
                CefShortcutAction::Undo
            };
        }
        if !is_macos && key.eq_ignore_ascii_case("y") && !mods.shift {
            return CefShortcutAction::Redo;
        }
    }
    if is_macos && mods.platform && mods.alt && mods.shift && !mods.control && key.eq_ignore_ascii_case("v") {
        return CefShortcutAction::Paste { plain: true };
    }
    let platform = if is_macos {
        crate::views::browser::BrowserShortcutPlatform::Mac
    } else {
        crate::views::browser::BrowserShortcutPlatform::Pc
    };
    if crate::views::browser::resolve_browser_view_command(key, mods, platform).is_some() {
        return CefShortcutAction::BrowserChromePassthrough;
    }
    if is_plain_printable_browser_key(key, mods, key_char) {
        return CefShortcutAction::DeferToIme;
    }
    CefShortcutAction::ForwardWebKey
}

pub(crate) fn classify_cef_shortcut_for_mode(
    key: &str,
    mods: Modifiers,
    key_char: Option<&str>,
    is_macos: bool,
    direct_game_input: bool,
) -> CefShortcutAction {
    if direct_game_input {
        let primary = if is_macos { mods.platform } else { mods.control };
        let bare = !mods.platform && !mods.control && !mods.alt && !mods.shift;
        if (bare && matches!(key.to_ascii_lowercase().as_str(), "pageup" | "pagedown"))
            || (primary
                && !mods.alt
                && matches!(key.to_ascii_lowercase().as_str(), "up" | "down"))
        {
            return CefShortcutAction::BrowserChromePassthrough;
        }
    }
    let action = classify_cef_shortcut(key, mods, key_char, is_macos);
    if direct_game_input && action == CefShortcutAction::DeferToIme {
        CefShortcutAction::ForwardWebKey
    } else {
        action
    }
}

/// Events emitted by `CefEngineSurface` up to `BrowserWorkspace`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CefEngineSurfaceEvent {
    OpenBrowserSettings,
    SwitchToNativeWkWebView { url: String },
    ReloadRequested { hard: bool },
    ImportBrowserSignIn,
    OpenBlockedPopup { tab_id: u64 },
    OpenUrlInNewTab { url: String, background: bool },
    StatusToast { zh: &'static str, en: &'static str },
}

pub(crate) fn format_download_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn format_download_dir_display(path: &str, fallback_dir: &std::path::Path) -> String {
    let dir = if !path.trim().is_empty() {
        std::path::Path::new(path)
            .parent()
            .unwrap_or(fallback_dir)
            .to_path_buf()
    } else {
        fallback_dir.to_path_buf()
    };
    if let Some(home) =
        crate::views::app_shell::local_subscription_bridge::resolve_local_home_dir()
    {
        if let Ok(rel) = dir.strip_prefix(&home) {
            let rel_str = rel.to_string_lossy();
            if rel_str.is_empty() {
                return "~".to_string();
            }
            return format!("~/{rel_str}");
        }
    }
    dir.file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| dir.to_string_lossy().to_string())
}

pub(crate) fn format_download_error_text(err: Option<&str>, is_zh: bool) -> String {
    match err {
        Some("too_large") => if is_zh {
            "文件超出大小限制"
        } else {
            "File exceeds size limit"
        }
        .to_string(),
        Some("canceled") => if is_zh {
            "已取消下载"
        } else {
            "Download canceled"
        }
        .to_string(),
        Some(other) if !other.trim().is_empty() => other.trim().to_string(),
        _ => if is_zh {
            "下载失败"
        } else {
            "Download failed"
        }
        .to_string(),
    }
}

/// ABA-safe identity key for the latest [`RenderImage`] cached on a [`CefEngineSurface`].
///
/// Retaining only a [`Weak<Vec<u8>>`] holds zero pixel memory once a frame is superseded while
/// proving the live `Arc<Vec<u8>>` allocation has not been freed and reused at the same address.
#[derive(Clone)]
struct CachedFrameKey {
    surface_ptr: usize,
    frame_id: u64,
    width: u32,
    height: u32,
    bgra_weak: Weak<Vec<u8>>,
    #[cfg(target_os = "macos")]
    io_surface_weak: Option<Weak<bot_browser::engine::frame::RetainedIoSurface>>,
}

impl CachedFrameKey {
    fn from_surface_frame(sf: &Arc<TabSurfaceFrame>, frame: &BgraFrame) -> Self {
        Self {
            surface_ptr: Arc::as_ptr(sf) as usize,
            frame_id: frame.frame_id,
            width: frame.width,
            height: frame.height,
            bgra_weak: Arc::downgrade(&frame.bgra),
            #[cfg(target_os = "macos")]
            io_surface_weak: frame.io_surface.as_ref().map(Arc::downgrade),
        }
    }

    fn matches_frame(&self, sf: &Arc<TabSurfaceFrame>, frame: &BgraFrame) -> bool {
        if self.surface_ptr != Arc::as_ptr(sf) as usize
            || self.frame_id != frame.frame_id
            || self.width != frame.width
            || self.height != frame.height
        {
            return false;
        }
        #[cfg(target_os = "macos")]
        if let (Some(cached_io), Some(frame_io)) = (&self.io_surface_weak, &frame.io_surface) {
            return cached_io.strong_count() > 0
                && std::ptr::eq(cached_io.as_ptr(), Arc::as_ptr(frame_io));
        }
        self.bgra_weak.strong_count() > 0
            && std::ptr::eq(self.bgra_weak.as_ptr(), Arc::as_ptr(&frame.bgra))
    }
}

/// Staged unrendered BGRA8 frame awaiting promotion to a GPUI [`RenderImage`] (or zero-copy macOS
/// [`gpui::SurfaceSource`]) on the next vsync. Holding the raw [`BgraFrame`] until paint lets
/// superseded frames recycle their 8–20 MB `Vec<u8>` straight back into [`TabSurfaceFrame`]'s
/// bounded buffer pool instead of freeing every burst frame.
type StagedBgraFrame = (Arc<TabSurfaceFrame>, u64, CachedFrameKey, BgraFrame);

fn replace_staged_bgra_frame(
    slot: &mut Option<StagedBgraFrame>,
    next: Option<StagedBgraFrame>,
) -> bool {
    let prev = match next {
        Some(entry) => slot.replace(entry),
        None => slot.take(),
    };
    prev.is_some_and(|(old_sf, _, _, old_frame)| old_sf.recycle_frame(old_frame))
}

/// Interactive GPUI viewport backed by OpenCode's out-of-process CEF 156 sidecar (`CefEngineHost`).
pub struct CefEngineSurface {
    host: Arc<CefEngineHost>,
    tab_id: u64,
    surface_frame: Option<Arc<TabSurfaceFrame>>,
    pending_bgra_frame: Option<StagedBgraFrame>,
    rendered_frame: Option<Arc<RenderImage>>,
    #[cfg(target_os = "macos")]
    rendered_surface: Option<gpui::SurfaceSource>,
    #[cfg(target_os = "macos")]
    _rendered_io_surface: Option<Arc<bot_browser::engine::frame::RetainedIoSurface>>,
    showing_previous_tab_frame: bool,
    cached_frame_key: Option<CachedFrameKey>,
    fallback_preview: Option<Arc<RenderImage>>,
    frame_pixel_size: Option<(u32, u32)>,
    rendered_generation: u64,
    viewport_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    last_sent_viewport: (u32, u32, u32),
    last_scale_factor: f32,
    last_aspect_repair_at: Option<Instant>,
    force_next_resize: bool,
    resize_watchdog_generation: u64,
    pending_resize_target: Option<(u32, u32, u32)>,
    pressed_buttons_mask: u8,
    last_engine_ready: bool,
    interactive_enabled: bool,
    focus_handle: FocusHandle,
    tokio_handle: Option<tokio::runtime::Handle>,
    palette: TdesktopThemePalette,
    language_id: String,
    wake_generation: u64,
    waker_slot_id: u64,
    last_host_state_generation: u64,
    last_frame_notify_at: Instant,
    pending_vsync_notify_at: Option<Instant>,
    display_refresh_fps: u32,
    last_render_vsync_at: Option<Instant>,
    high_refresh_vsync_streak: u8,
    last_requested_host_fps: Option<u32>,
    visible: bool,
    last_user_input_at: Instant,
    dismissed_download_banner: Option<(String, DownloadState)>,
    ime_preedit: Option<String>,
    ime_selected_range: Option<std::ops::Range<usize>>,
    last_ime_commit_at: Option<Instant>,
    last_pointer_down_pos: Option<Point<Pixels>>,
    last_plain_key_mods: u8,
    direct_game_input: bool,
    swipe_browse_passthrough: bool,
    last_color_scheme_dark: Option<bool>,
    tab_last_sent_viewport: HashMap<u64, (u32, u32, u32)>,
}

static NEXT_CEF_SURFACE_WAKER_SLOT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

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
        let display_refresh_fps = detect_display_refresh_fps();
        let waker_slot_id =
            NEXT_CEF_SURFACE_WAKER_SLOT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        cx.on_release(|this: &mut Self, cx: &mut App| {
            this.host.unregister_waker(this.waker_slot_id);
            this.recycle_pending_frame();
            if let Some(prev) = this.rendered_frame.take() {
                crate::ui::drop_exclusive_image_app(cx, prev);
            }
            #[cfg(target_os = "macos")]
            {
                this.rendered_surface = None;
                this._rendered_io_surface = None;
            }
            this.showing_previous_tab_frame = false;
            this.cached_frame_key = None;
            this.fallback_preview = None;
        })
        .detach();

        let mut this = Self {
            host,
            tab_id,
            surface_frame,
            pending_bgra_frame: None,
            rendered_frame: None,
            #[cfg(target_os = "macos")]
            rendered_surface: None,
            #[cfg(target_os = "macos")]
            _rendered_io_surface: None,
            showing_previous_tab_frame: false,
            cached_frame_key: None,
            fallback_preview: None,
            frame_pixel_size: None,
            rendered_generation: 0,
            viewport_bounds: Arc::new(Mutex::new(None)),
            last_sent_viewport: (0, 0, 0),
            last_scale_factor: 2.0,
            last_aspect_repair_at: None,
            force_next_resize: false,
            resize_watchdog_generation: 0,
            pending_resize_target: None,
            pressed_buttons_mask: 0,
            last_engine_ready: initial_ready,
            interactive_enabled: true,
            focus_handle: cx.focus_handle(),
            tokio_handle,
            palette,
            language_id,
            wake_generation: 0,
            waker_slot_id,
            last_host_state_generation: initial_state_gen,
            last_frame_notify_at: Instant::now() - Duration::from_secs(1),
            pending_vsync_notify_at: None,
            display_refresh_fps,
            last_render_vsync_at: None,
            high_refresh_vsync_streak: 0,
            last_requested_host_fps: None,
            visible: true,
            last_user_input_at: Instant::now() - Duration::from_secs(10),
            dismissed_download_banner: None,
            ime_preedit: None,
            ime_selected_range: None,
            last_ime_commit_at: None,
            last_pointer_down_pos: None,
            last_plain_key_mods: 0,
            direct_game_input: false,
            swipe_browse_passthrough: false,
            last_color_scheme_dark: None,
            tab_last_sent_viewport: HashMap::new(),
        };
        this.attach_host_waker(cx);
        this.sync_latest_frame(cx);
        this
    }

    #[inline]
    fn has_displayed_frame(&self) -> bool {
        #[cfg(target_os = "macos")]
        if self.rendered_surface.is_some() {
            return true;
        }
        self.rendered_frame.is_some()
    }

    #[inline]
    fn has_current_tab_frame(&self) -> bool {
        self.has_displayed_frame() && !self.showing_previous_tab_frame
    }

    fn recycle_pending_frame(&mut self) {
        let _ = replace_staged_bgra_frame(&mut self.pending_bgra_frame, None);
    }

    fn is_vsync_notify_pending(&self) -> bool {
        should_coalesce_vsync_notify(self.pending_vsync_notify_at, Instant::now())
    }

    /// Returns `true` strictly when this tab's surface has a frame generation strictly newer than
    /// what is currently rendered (or a surface rebind/clear is needed), preventing wasted GPUI
    /// re-renders when sibling background pooled tabs paint or duplicate wakes arrive.
    fn has_newer_surface_frame(&self) -> bool {
        if let Some((ref staged_sf, staged_gen, _, _)) = self.pending_bgra_frame {
            let same_surface = self
                .surface_frame
                .as_ref()
                .is_some_and(|cur| Arc::ptr_eq(cur, staged_sf));
            if same_surface
                && (!self.has_current_tab_frame() || staged_gen > self.rendered_generation)
            {
                return true;
            }
        }
        let Some(host_sf) = self.host.tab_surface(self.tab_id) else {
            return self.surface_frame.is_some() && self.has_displayed_frame();
        };
        let same_surface = self
            .surface_frame
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &host_sf));
        let cur_gen = host_sf.generation();
        if cur_gen == 0 {
            return !same_surface && self.has_displayed_frame();
        }
        if !same_surface || !self.has_current_tab_frame() {
            return true;
        }
        let latest_known_gen = self
            .pending_bgra_frame
            .as_ref()
            .filter(|(sf, _, _, _)| Arc::ptr_eq(sf, &host_sf))
            .map(|(_, g, _, _)| (*g).max(self.rendered_generation))
            .unwrap_or(self.rendered_generation);
        cur_gen > latest_known_gen
    }

    /// Synchronizes the CEF sidecar's offscreen frame rate with this surface's visibility,
    /// interaction mode, and detected display refresh rate (`60..=120` Hz in `direct_game_input`
    /// Swipe Feed mode; throttles hidden Swipe Feed hosts cleanly without affecting shared hosts).
    fn sync_host_frame_rate(&mut self) {
        if self.visible {
            let target = desired_cef_frame_rate_fps(
                true,
                self.interactive_enabled,
                self.direct_game_input,
                self.display_refresh_fps,
            );
            if self.last_requested_host_fps != Some(target) {
                self.last_requested_host_fps = Some(target);
                self.host.set_frame_rate(target);
            }
        } else if self.direct_game_input {
            let target = desired_cef_frame_rate_fps(
                false,
                self.interactive_enabled,
                true,
                self.display_refresh_fps,
            );
            if self.last_requested_host_fps != Some(target) {
                self.last_requested_host_fps = Some(target);
                self.host.set_frame_rate(target);
            }
            self.host.sleep_pooled_tab(self.tab_id);
        }
    }

    /// Updates the detected display refresh rate (e.g. 60 or 120 Hz) and pushes the matched
    /// `HostMsg::SetFrameRate` when this surface is active.
    pub fn set_display_refresh_fps(&mut self, fps: u32) {
        let clamped = fps.clamp(30, 240);
        if self.display_refresh_fps != clamped {
            self.display_refresh_fps = clamped;
            self.sync_host_frame_rate();
        }
    }

    pub fn display_refresh_fps(&self) -> u32 {
        self.display_refresh_fps
    }

    /// Returns live transport, coalescing, decode-latency, delivery FPS, and buffer-pool stats
    /// for the active tab's [`TabSurfaceFrame`].
    pub fn transport_stats(&self) -> Option<FrameTransportStats> {
        self.surface_frame
            .as_ref()
            .map(|sf| sf.transport_stats())
            .or_else(|| self.host.tab_frame_stats(self.tab_id))
    }

    /// Updates whether this browser surface is currently shown and unoccluded. When hidden,
    /// pure video frame uploads are paused to save Metal/GPU texture allocation and CPU copies.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        self.pending_vsync_notify_at = None;
        self.sync_host_frame_rate();
        if visible {
            self.last_sent_viewport = (0, 0, 0);
            self.last_aspect_repair_at = None;
            self.force_next_resize = true;
            if self.sync_latest_frame(cx) {
                self.last_frame_notify_at = Instant::now();
            }
            cx.notify();
        } else {
            self.recycle_pending_frame();
            self.resize_watchdog_generation = self.resize_watchdog_generation.wrapping_add(1);
            self.pending_resize_target = None;
        }
    }

    /// Forces the next layout pass to re-sync viewport bounds and trigger a fresh CEF repaint
    /// (used on user Reload / Hard Reload so blank or stale frames always recover immediately).
    pub fn request_repaint_resize(&mut self) {
        self.last_sent_viewport = (0, 0, 0);
        self.last_aspect_repair_at = None;
        self.force_next_resize = true;
    }

    /// Signals that the hosting view layout changed (e.g. Full View <-> Split View, SidePanel
    /// split/maximize/swap, or Browser Workspace <-> Chat+SidePanel). Forces the next GPUI paint
    /// pass to re-measure bounds, push a forced resize to CEF, and verify frame convergence.
    pub fn notify_view_transition(&mut self, cx: &mut Context<Self>) {
        self.last_sent_viewport = (0, 0, 0);
        self.last_aspect_repair_at = None;
        self.force_next_resize = true;
        cx.notify();
    }

    fn frame_sync_interval(&self) -> Duration {
        if !self.interactive_enabled {
            // AI-watching mode: 10 FPS live preview is plenty smooth and cuts GPU uploads 6x.
            Duration::from_millis(100)
        } else if self.direct_game_input
            || self.last_user_input_at.elapsed() < Duration::from_millis(1500)
        {
            // Active human input or live interactive Swipe Feed / 3D stage: zero artificial timer
            // delay — rely directly on GPUI vsync coalescing (`pending_vsync_notify_at` +
            // `window.request_animation_frame()`) for minimum-latency 60–120 FPS delivery!
            Duration::ZERO
        } else {
            // Passive visible browsing (no recent user input): 30 FPS saves half the GPU copies.
            Duration::from_millis(33)
        }
    }

    /// Pulls the latest unrendered [`BgraFrame`] into `pending_bgra_frame`, immediately recycling
    /// any superseded staged pixel buffer back to [`TabSurfaceFrame`]'s bounded buffer pool.
    fn stage_latest_frame(&mut self) -> bool {
        let host_sf = self.host.tab_surface(self.tab_id);
        match (&self.surface_frame, &host_sf) {
            (Some(cur), Some(latest)) if Arc::ptr_eq(cur, latest) => {}
            (_, Some(latest)) => {
                self.recycle_pending_frame();
                self.surface_frame = Some(Arc::clone(latest));
                self.rendered_generation = 0;
                self.last_aspect_repair_at = None;
                self.showing_previous_tab_frame = self.has_displayed_frame();
            }
            (Some(_), None) => {
                self.recycle_pending_frame();
                self.surface_frame = None;
                return self.has_displayed_frame();
            }
            (None, None) => return false,
        }
        let Some(sf) = self.surface_frame.as_ref().cloned() else {
            return false;
        };
        let staged_gen = self
            .pending_bgra_frame
            .as_ref()
            .filter(|(s, _, _, _)| Arc::ptr_eq(s, &sf))
            .map(|(_, g, _, _)| *g)
            .unwrap_or(0);
        let min_gen = if self.has_current_tab_frame() {
            self.rendered_generation.max(staged_gen)
        } else {
            staged_gen
        };
        let Some((frame_gen, frame)) = sf.take_latest_if_newer(min_gen) else {
            return self.pending_bgra_frame.is_some();
        };
        if self.has_current_tab_frame()
            && self
                .cached_frame_key
                .as_ref()
                .is_some_and(|k| k.matches_frame(&sf, &frame))
        {
            let _ = sf.recycle_frame(frame);
            self.rendered_generation = frame_gen;
            return false;
        }
        let key = CachedFrameKey::from_surface_frame(&sf, &frame);
        let _ = replace_staged_bgra_frame(
            &mut self.pending_bgra_frame,
            Some((sf, frame_gen, key, frame)),
        );
        true
    }

    fn attach_host_waker(&mut self, cx: &mut Context<Self>) {
        self.wake_generation = self.wake_generation.wrapping_add(1);
        let gen_id = self.wake_generation;
        let (tx, mut rx) = mpsc::unbounded::<()>();
        let waker: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = tx.unbounded_send(());
        });
        self.host.register_waker(self.waker_slot_id, waker);

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while rx.next().await.is_some() {
                // Coalesce burst wakes in the channel.
                while rx.try_recv().is_ok() {}

                // Gate wakes on actual state or active-tab frame_gen changes, and coalesce
                // within a single display vsync so we never trigger redundant GPUI re-renders
                // or pile multiple `cx.notify()` calls per vsync.
                let decision = weak
                    .read_with(app, |this, _| {
                        if this.wake_generation != gen_id {
                            return (false, false, None);
                        }
                        let state_changed =
                            this.host.state_generation() != this.last_host_state_generation;
                        if state_changed {
                            return (true, true, None);
                        }
                        if !this.visible || !this.has_newer_surface_frame() {
                            return (true, false, None);
                        }
                        if this.is_vsync_notify_pending() {
                            // A vsync render is already pending and will claim the freshest frame
                            // directly in `render()`, recycling any intermediate frames in-place.
                            return (true, false, None);
                        }
                        let interval = this.frame_sync_interval();
                        let wait = interval.checked_sub(this.last_frame_notify_at.elapsed());
                        (true, true, wait)
                    })
                    .ok();
                let Some((alive_check, should_proceed, wait_dur)) = decision else {
                    break;
                };
                if !alive_check {
                    break;
                }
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
                        let frame_ready = if this.visible && this.has_newer_surface_frame() {
                            if !state_changed && this.is_vsync_notify_pending() {
                                false
                            } else if !this.has_current_tab_frame() {
                                // First frame (or first frame after tab switch): promote
                                // synchronously so observers see the new tab immediately on notify.
                                this.sync_latest_frame(cx)
                            } else {
                                // Steady state: stage raw `BgraFrame` and convert once on vsync
                                // `render()`, recycling superseded frames back to the pool.
                                this.stage_latest_frame()
                            }
                        } else {
                            false
                        };
                        if frame_ready || state_changed {
                            let now = Instant::now();
                            this.last_frame_notify_at = now;
                            if frame_ready {
                                this.pending_vsync_notify_at = Some(now);
                            }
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

    pub fn set_host_and_tab(
        &mut self,
        host: Arc<CefEngineHost>,
        tab_id: u64,
        cx: &mut Context<Self>,
    ) {
        if Arc::ptr_eq(&self.host, &host) {
            self.set_tab_id(tab_id, cx);
            return;
        }
        let prev_tab_id = self.tab_id;
        if self.ime_preedit.take().is_some_and(|p| !p.is_empty()) && self.interactive_enabled {
            self.host.send_ime(prev_tab_id, None, Some(String::new()));
        }
        self.recycle_pending_frame();
        self.pending_vsync_notify_at = None;
        self.last_requested_host_fps = None;
        self.last_color_scheme_dark = None;
        self.tab_last_sent_viewport.clear();
        self.host.unregister_waker(self.waker_slot_id);
        self.host = host;
        self.last_host_state_generation = self.host.state_generation();
        self.last_engine_ready = self.host.status().is_ready();
        self.host.set_ui_visible(self.visible);
        self.sync_host_frame_rate();
        self.attach_host_waker(cx);
        // Force `set_tab_id` to rebind surface frames and viewport even when both hosts
        // share the same numeric tab ID (e.g. `tab_id == 1`).
        self.tab_id = u64::MAX;
        self.set_tab_id(tab_id, cx);
    }

    fn record_tab_sent_viewport(&mut self, tab_id: u64, viewport: (u32, u32, u32)) {
        if self.tab_last_sent_viewport.len() >= 32 && !self.tab_last_sent_viewport.contains_key(&tab_id)
        {
            if let Some(evict) = self.tab_last_sent_viewport.keys().next().copied() {
                self.tab_last_sent_viewport.remove(&evict);
            }
        }
        self.tab_last_sent_viewport.insert(tab_id, viewport);
    }

    pub fn set_tab_id(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        if self.tab_id == tab_id {
            let frame_changed = self.sync_latest_frame(cx);
            let needs_repair = self.visible
                && self.viewport_bounds.lock().is_some_and(|bounds| {
                    self.force_next_resize || !self.frame_converged_for_bounds(bounds)
                });
            if needs_repair {
                self.last_sent_viewport = (0, 0, 0);
                self.last_aspect_repair_at = None;
                self.force_next_resize = true;
                cx.notify();
            } else if frame_changed {
                cx.notify();
            }
            return;
        }
        let prev_tab_id = self.tab_id;
        if self.ime_preedit.take().is_some_and(|p| !p.is_empty()) && self.interactive_enabled {
            self.host.send_ime(prev_tab_id, None, Some(String::new()));
        }
        self.recycle_pending_frame();
        self.pending_vsync_notify_at = None;
        self.ime_selected_range = None;
        self.last_ime_commit_at = None;
        self.last_pointer_down_pos = None;
        self.tab_id = tab_id;
        self.surface_frame = self.host.tab_surface(tab_id);
        self.rendered_generation = 0;
        self.last_sent_viewport = (0, 0, 0);
        self.last_aspect_repair_at = None;
        self.resize_watchdog_generation = self.resize_watchdog_generation.wrapping_add(1);
        self.pending_resize_target = None;
        self.pressed_buttons_mask = 0;
        self.dismissed_download_banner = None;
        // Retain the previous displayed frame/surface across warm tab switches until the new tab
        // delivers frame #1 (eliminating blank "Loading page..." flashes). Callers that want an
        // explicit blank/cover state (e.g. cold slides) still invoke `clear_rendered_frame()`.
        self.showing_previous_tab_frame = self.has_displayed_frame();
        self.cached_frame_key = None;
        if !self.showing_previous_tab_frame {
            self.frame_pixel_size = None;
        }
        if self.visible && self.direct_game_input {
            self.sync_host_frame_rate();
        }
        // Proactively push our known desktop pane size to the newly selected tab BEFORE first
        // paint so tab opens/switches never flash a wide `1280x800` letterboxed window — unless a
        // layout view transition is already pending (in which case `viewport_bounds` belongs to
        // the previous layout and we wait for the upcoming `canvas` paint to measure the new box).
        let proactive_target = if !self.force_next_resize {
            let current_bounds = *self.viewport_bounds.lock();
            current_bounds.and_then(|bounds| {
                let raw_w = f32::from(bounds.size.width);
                let raw_h = f32::from(bounds.size.height);
                if raw_w.is_finite() && raw_h.is_finite() && raw_w >= 120.0 && raw_h >= 120.0 {
                    let w = raw_w.round().max(120.0) as u32;
                    let h = raw_h.round().max(120.0) as u32;
                    let scale = self.last_scale_factor.clamp(1.0, 4.0);
                    let scale_q = (scale * 100.0).round() as u32;
                    let target_vp = (w, h, scale_q);
                    let host_matches = self.host.tab(tab_id).is_some_and(|t| {
                        let t_scale_q = (t.scale.clamp(1.0, 4.0) * 100.0).round() as u32;
                        (t.viewport_pt.0 - w as f32).abs() <= 1.0
                            && (t.viewport_pt.1 - h as f32).abs() <= 1.0
                            && t_scale_q.abs_diff(scale_q) <= 1
                    });
                    let cached_matches =
                        self.tab_last_sent_viewport.get(&tab_id).copied() == Some(target_vp);
                    let tab_viewport_matches = host_matches || cached_matches;
                    self.last_sent_viewport = target_vp;
                    if !tab_viewport_matches {
                        self.record_tab_sent_viewport(tab_id, target_vp);
                        self.host
                            .resize_from_ui(tab_id, w as f32, h as f32, scale, false);
                    }
                    Some((bounds, target_vp))
                } else {
                    None
                }
            })
        } else {
            None
        };
        self.sync_latest_frame(cx);
        if self.visible
            && let Some((bounds, target)) = proactive_target
            && self.host.status().is_ready()
            && !self.frame_converged_for_bounds(bounds)
        {
            self.arm_resize_convergence_watchdog(target, self.rendered_generation, cx);
        }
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
        let changed = self.interactive_enabled != enabled;
        self.interactive_enabled = enabled;
        if !enabled {
            self.pressed_buttons_mask = 0;
            if self.ime_preedit.take().is_some_and(|p| !p.is_empty()) {
                self.host.send_ime(self.tab_id, None, Some(String::new()));
            }
            self.ime_selected_range = None;
            self.last_ime_commit_at = None;
        }
        if changed {
            self.sync_host_frame_rate();
        }
    }

    pub fn is_direct_game_input(&self) -> bool {
        self.direct_game_input
    }

    /// Enables or disables direct gameplay keyboard mode: bypasses IME deferral for gameplay keys
    /// (Arrows, WASD, Space, Enter, Escape, digits, punctuation) with paired KeyDown/KeyUp +
    /// `stop_propagation()`, disables macOS Press-and-Hold accent popups, and requests full
    /// display-matched CEF frame rate (`60..=120` Hz) synced directly to GPUI vsync.
    pub fn set_direct_game_input(&mut self, enabled: bool) {
        let changed = self.direct_game_input != enabled;
        self.direct_game_input = enabled;
        if enabled {
            self.ime_preedit = None;
            self.ime_selected_range = None;
            self.last_ime_commit_at = None;
            self.last_plain_key_mods = 0;
        }
        if changed || enabled {
            self.sync_host_frame_rate();
        }
    }

    /// Immediately clears the displayed frame and enqueues its GPU atlas texture for deferred
    /// release so switching to a cold slide never leaves a previous game frame visible.
    pub fn clear_rendered_frame(&mut self) {
        self.recycle_pending_frame();
        self.pending_vsync_notify_at = None;
        if let Some(prev) = self.rendered_frame.take() {
            crate::ui::enqueue_evicted_render_image(prev);
        }
        #[cfg(target_os = "macos")]
        {
            self.rendered_surface = None;
            self._rendered_io_surface = None;
        }
        self.showing_previous_tab_frame = false;
        if let Some(prev_fb) = self.fallback_preview.take() {
            crate::ui::enqueue_evicted_render_image(prev_fb);
        }
        self.cached_frame_key = None;
        self.frame_pixel_size = None;
        self.rendered_generation = 0;
    }

    pub fn is_swipe_browse_passthrough(&self) -> bool {
        self.swipe_browse_passthrough
    }

    /// When enabled (Swipe Feed `Browse` / `passive_cinema` mode), vertical wheel events bypass
    /// the 5-hop `GPUI -> CEF IPC -> WebGL JS -> Loopback HTTP -> GPUI` round-trip and bubble
    /// straight to `ScenesWorkspace::render`'s `SwipeWheelController` at 0ms latency.
    pub fn set_swipe_browse_passthrough(&mut self, enabled: bool) {
        self.swipe_browse_passthrough = enabled;
    }

    pub fn set_palette(
        &mut self,
        palette: TdesktopThemePalette,
        language_id: String,
        cx: &mut Context<Self>,
    ) {
        let is_dark = palette.openbot_palette().scheme.is_dark();
        let palette_changed = self.palette != palette || self.language_id != language_id;
        let color_scheme_changed = self.last_color_scheme_dark != Some(is_dark);
        if !palette_changed && !color_scheme_changed {
            return;
        }
        self.palette = palette;
        self.language_id = language_id;
        if color_scheme_changed {
            self.last_color_scheme_dark = Some(is_dark);
            self.host.set_color_scheme(is_dark);
        }
        if palette_changed {
            cx.notify();
        }
    }

    pub fn rendered_image(&self) -> Option<&Arc<RenderImage>> {
        self.rendered_frame.as_ref().or(self.fallback_preview.as_ref())
    }

    /// Returns `true` when this surface currently has a live frame to display — either a
    /// zero-copy macOS `IOSurface`/`CVPixelBuffer` (`rendered_surface`) or a CPU-uploaded
    /// `RenderImage` (`rendered_frame`).
    pub fn has_rendered_frame(&self) -> bool {
        self.has_displayed_frame()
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

    fn install_rendered_frame(
        &mut self,
        img: Arc<RenderImage>,
        dims: (u32, u32),
        generation: u64,
        key: CachedFrameKey,
    ) -> Option<Arc<RenderImage>> {
        #[cfg(target_os = "macos")]
        {
            self.rendered_surface = None;
            self._rendered_io_surface = None;
        }
        let prev = self.rendered_frame.replace(img);
        self.showing_previous_tab_frame = false;
        self.cached_frame_key = Some(key);
        self.fallback_preview = None;
        self.frame_pixel_size = Some(dims);
        self.rendered_generation = generation;
        if self.pending_resize_target.is_some()
            && (*self.viewport_bounds.lock())
                .is_some_and(|bounds| self.frame_matches_bounds_aspect(bounds))
        {
            self.pending_resize_target = None;
            self.resize_watchdog_generation = self.resize_watchdog_generation.wrapping_add(1);
        }
        prev
    }

    #[cfg(target_os = "macos")]
    fn install_rendered_surface(
        &mut self,
        surface_src: gpui::SurfaceSource,
        io_surface: Arc<bot_browser::engine::frame::RetainedIoSurface>,
        dims: (u32, u32),
        generation: u64,
        key: CachedFrameKey,
    ) -> Option<Arc<RenderImage>> {
        let prev = self.rendered_frame.take();
        self.rendered_surface = Some(surface_src);
        self._rendered_io_surface = Some(io_surface);
        self.showing_previous_tab_frame = false;
        self.cached_frame_key = Some(key);
        self.fallback_preview = None;
        self.frame_pixel_size = Some(dims);
        self.rendered_generation = generation;
        if self.pending_resize_target.is_some()
            && (*self.viewport_bounds.lock())
                .is_some_and(|bounds| self.frame_matches_bounds_aspect(bounds))
        {
            self.pending_resize_target = None;
            self.resize_watchdog_generation = self.resize_watchdog_generation.wrapping_add(1);
        }
        prev
    }

    fn sync_latest_frame_inner(&mut self) -> (bool, Option<Arc<RenderImage>>) {
        let mut replaced_stale_frame: Option<Arc<RenderImage>> = None;
        let host_sf = self.host.tab_surface(self.tab_id);
        match (&self.surface_frame, &host_sf) {
            (Some(cur), Some(latest)) if Arc::ptr_eq(cur, latest) => {}
            (_, Some(latest)) => {
                // Tab surface was newly created or replaced by `respawn_tab` on the exact same
                // `tab_id`: rebind immediately, recycle any staged buffer, and retain the previous
                // displayed frame until frame #1 arrives so warm switches never flash blank.
                self.recycle_pending_frame();
                self.surface_frame = Some(Arc::clone(latest));
                self.rendered_generation = 0;
                self.last_aspect_repair_at = None;
                self.showing_previous_tab_frame = self.has_displayed_frame();
                self.cached_frame_key = None;
                if !self.showing_previous_tab_frame {
                    self.frame_pixel_size = None;
                }
            }
            (Some(_), None) => {
                self.recycle_pending_frame();
                self.surface_frame = None;
                let had_displayed = self.has_displayed_frame();
                replaced_stale_frame = self.rendered_frame.take();
                #[cfg(target_os = "macos")]
                {
                    self.rendered_surface = None;
                    self._rendered_io_surface = None;
                }
                self.showing_previous_tab_frame = false;
                self.cached_frame_key = None;
                self.frame_pixel_size = None;
                return (had_displayed, replaced_stale_frame);
            }
            (None, None) => return (false, None),
        }
        let Some(sf) = self.surface_frame.as_ref().cloned() else {
            return (replaced_stale_frame.is_some(), replaced_stale_frame);
        };
        let staged_gen = self
            .pending_bgra_frame
            .as_ref()
            .filter(|(s, _, _, _)| Arc::ptr_eq(s, &sf))
            .map(|(_, g, _, _)| *g)
            .unwrap_or(0);
        let min_gen = if self.has_current_tab_frame() {
            self.rendered_generation.max(staged_gen)
        } else {
            staged_gen
        };
        let next_frame = if let Some((generation, frame)) = sf.take_latest_if_newer(min_gen) {
            // A fresher frame arrived since staging; recycle the superseded staged buffer first!
            self.recycle_pending_frame();
            let key = CachedFrameKey::from_surface_frame(&sf, &frame);
            Some((generation, key, frame))
        } else if let Some((staged_sf, generation, key, frame)) = self.pending_bgra_frame.take() {
            if !Arc::ptr_eq(&staged_sf, &sf)
                || (self.has_current_tab_frame() && generation <= self.rendered_generation)
            {
                let _ = staged_sf.recycle_frame(frame);
                None
            } else {
                Some((generation, key, frame))
            }
        } else {
            None
        };
        let Some((generation, key, frame)) = next_frame else {
            return (replaced_stale_frame.is_some(), replaced_stale_frame);
        };
        if self.has_current_tab_frame()
            && self
                .cached_frame_key
                .as_ref()
                .is_some_and(|cached| cached.matches_frame(&sf, &frame))
        {
            let _ = sf.recycle_frame(frame);
            self.rendered_generation = generation;
            return (false, None);
        }
        #[cfg(target_os = "macos")]
        if let Some(io_surf) = frame.io_surface.clone() {
            if frame.width > 0 && frame.height > 0 {
                if let Some(surface_src) =
                    unsafe { gpui::SurfaceSource::from_iosurface_ptr(io_surf.as_ptr()) }
                {
                    let dims = (frame.width, frame.height);
                    let _ = sf.recycle_arc_buffer(frame.bgra);
                    return (
                        true,
                        self.install_rendered_surface(
                            surface_src,
                            io_surf,
                            dims,
                            generation,
                            key,
                        )
                        .or(replaced_stale_frame),
                    );
                }
            }
        }
        match bgra_frame_into_render_image_with_surface(frame, Some(&sf)) {
            Ok((img, dims)) => (
                true,
                self.install_rendered_frame(img, dims, generation, key)
                    .or(replaced_stale_frame),
            ),
            Err(_) => (replaced_stale_frame.is_some(), replaced_stale_frame),
        }
    }

    pub fn sync_latest_frame(&mut self, _cx: &mut Context<Self>) -> bool {
        let (updated, prev) = self.sync_latest_frame_inner();
        if let Some(prev) = prev {
            crate::ui::enqueue_evicted_render_image(prev);
        }
        updated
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

    fn frame_converged_for_bounds(&self, bounds: Bounds<Pixels>) -> bool {
        self.has_current_tab_frame()
            && self.frame_pixel_size.is_some()
            && self.frame_matches_bounds_aspect(bounds)
    }

    fn arm_resize_convergence_watchdog(
        &mut self,
        target: (u32, u32, u32),
        base_generation: u64,
        cx: &mut Context<Self>,
    ) {
        self.resize_watchdog_generation = self.resize_watchdog_generation.wrapping_add(1);
        let gen_id = self.resize_watchdog_generation;
        self.pending_resize_target = Some(target);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            const RETRY_DELAYS_MS: [u64; 4] = [90, 180, 350, 650];
            for delay_ms in RETRY_DELAYS_MS {
                app.background_executor()
                    .timer(Duration::from_millis(delay_ms))
                    .await;
                let keep_going = weak
                    .update(app, |this, scx| {
                        if this.resize_watchdog_generation != gen_id || !this.visible {
                            return false;
                        }
                        let frame_updated = this.sync_latest_frame(scx);
                        let Some(cur_bounds) = *this.viewport_bounds.lock() else {
                            this.pending_resize_target = None;
                            return false;
                        };
                        let raw_w = f32::from(cur_bounds.size.width);
                        let raw_h = f32::from(cur_bounds.size.height);
                        if !raw_w.is_finite()
                            || !raw_h.is_finite()
                            || raw_w < 120.0
                            || raw_h < 120.0
                        {
                            this.pending_resize_target = None;
                            return false;
                        }
                        let tab_snap = this.host.tab(this.tab_id);
                        if tab_snap.as_ref().is_some_and(|t| t.device.is_some()) {
                            this.pending_resize_target = None;
                            return false;
                        }
                        let cw = raw_w.round().max(120.0) as u32;
                        let ch = raw_h.round().max(120.0) as u32;
                        let cscale = this.last_scale_factor.clamp(1.0, 4.0);
                        let cscale_q = (cscale * 100.0).round() as u32;
                        let aspect_ok = this.frame_converged_for_bounds(cur_bounds);
                        let vp_ok = tab_snap.as_ref().is_some_and(|t| {
                            (t.viewport_pt.0 - cw as f32).abs() <= 2.0
                                && (t.viewport_pt.1 - ch as f32).abs() <= 2.0
                        });
                        let pixel_scale_ok = this.frame_pixel_size.is_some_and(|(fw, fh)| {
                            let ew = (cw as f32 * cscale).max(1.0);
                            let eh = (ch as f32 * cscale).max(1.0);
                            (fw as f32 - ew).abs() / ew <= 0.12
                                && (fh as f32 - eh).abs() / eh <= 0.12
                        });
                        if aspect_ok
                            && vp_ok
                            && (this.rendered_generation > base_generation || pixel_scale_ok)
                        {
                            this.pending_resize_target = None;
                            if frame_updated {
                                scx.notify();
                            }
                            return false;
                        }
                        if this.host.status().is_ready() {
                            this.last_sent_viewport = (cw, ch, cscale_q);
                            this.last_aspect_repair_at = Some(Instant::now());
                            this.host.resize_from_ui(
                                this.tab_id,
                                cw as f32,
                                ch as f32,
                                cscale,
                                true,
                            );
                            scx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
            let _ = weak.update(app, |this, _| {
                if this.resize_watchdog_generation == gen_id {
                    this.pending_resize_target = None;
                }
            });
        })
        .detach();
    }

    pub fn sync_bounds_and_resize(
        &mut self,
        bounds: Bounds<Pixels>,
        scale: f32,
        cx: &mut Context<Self>,
    ) {
        let raw_w = f32::from(bounds.size.width);
        let raw_h = f32::from(bounds.size.height);
        if !raw_w.is_finite() || !raw_h.is_finite() || raw_w < 120.0 || raw_h < 120.0 {
            // Skip transient GPUI layout/collapse bounds so CEF never receives a degenerate
            // tiny viewport that breaks page layout or produces blank frames.
            return;
        }
        let prev_bounds = *self.viewport_bounds.lock();
        let bounds_significantly_changed = prev_bounds.is_none_or(|pb| {
            (f32::from(pb.size.width) - raw_w).abs() > 2.0
                || (f32::from(pb.size.height) - raw_h).abs() > 2.0
        });
        *self.viewport_bounds.lock() = Some(bounds);
        let clamped_scale = scale.clamp(1.0, 4.0);
        self.last_scale_factor = clamped_scale;
        let is_ready = self.host.status().is_ready();
        if is_ready && !self.last_engine_ready {
            self.last_sent_viewport = (0, 0, 0);
            self.last_aspect_repair_at = None;
            self.force_next_resize = true;
        }
        self.last_engine_ready = is_ready;

        let w = raw_w.round().max(120.0) as u32;
        let h = raw_h.round().max(120.0) as u32;
        let scale_q = (clamped_scale * 100.0).round() as u32;
        let forced = std::mem::take(&mut self.force_next_resize);
        if forced || (w, h, scale_q) != self.last_sent_viewport {
            let (prev_w, prev_h, _) = self.last_sent_viewport;
            self.last_sent_viewport = (w, h, scale_q);
            self.record_tab_sent_viewport(self.tab_id, (w, h, scale_q));
            self.last_aspect_repair_at = None;
            self.host
                .resize_from_ui(self.tab_id, w as f32, h as f32, clamped_scale, forced);
            if bounds_significantly_changed || forced {
                // Re-evaluate `fit_mode` against the newly measured bounds without waiting for
                // unrelated user input.
                cx.notify();
            }
            if self.visible && is_ready {
                let is_plain_adaptive = self
                    .host
                    .tab(self.tab_id)
                    .is_some_and(|t| t.device.is_none());
                let large_jump = prev_w == 0
                    || prev_h == 0
                    || w.abs_diff(prev_w) >= 32
                    || h.abs_diff(prev_h) >= 32;
                if is_plain_adaptive
                    && (forced || large_jump || !self.frame_converged_for_bounds(bounds))
                {
                    self.arm_resize_convergence_watchdog(
                        (w, h, scale_q),
                        self.rendered_generation,
                        cx,
                    );
                }
            }
        } else if is_ready {
            // Self-heal if a programmatic resize or dropped post-resize Mach frame left the
            // rendered image stuck at a mismatched aspect ratio (floating letterboxed window).
            let tab_snap = self.host.tab(self.tab_id);
            let is_plain_adaptive = tab_snap.as_ref().is_some_and(|t| t.device.is_none());
            if is_plain_adaptive {
                let aspect_drifted = !self.frame_converged_for_bounds(bounds)
                    && (self.has_displayed_frame() || self.fallback_preview.is_some());
                let vp_drifted = tab_snap.as_ref().is_some_and(|t| {
                    (t.viewport_pt.0 - w as f32).abs() > 2.0
                        || (t.viewport_pt.1 - h as f32).abs() > 2.0
                });
                let missing_frame_kick =
                    !self.has_current_tab_frame() && tab_snap.as_ref().is_some_and(|t| !t.loading);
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
                    if self.visible && self.pending_resize_target.is_none() {
                        self.arm_resize_convergence_watchdog(
                            (w, h, scale_q),
                            self.rendered_generation,
                            cx,
                        );
                    }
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

    fn render_unsupported_video_bar(
        &self,
        info: &UnsupportedVideoInfo,
        tab_url: &str,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = self.palette.openbot_palette();
        let tab_id = self.tab_id;
        let trimmed_src = info.src.trim();
        let has_src = !trimmed_src.is_empty() && browser_policy::download_url_allowed(trimmed_src);
        let src_play = trimmed_src.to_string();
        let src_dl = trimmed_src.to_string();
        let fname_play = if info.filename.trim().is_empty() {
            "video.mp4".to_string()
        } else {
            info.filename.clone()
        };
        let fname_dl = fname_play.clone();
        let open_url = if !info.page_url.trim().is_empty() {
            info.page_url.clone()
        } else {
            tab_url.to_string()
        };
        let open_url_ext = open_url.clone();
        let has_open_url = open_url.starts_with("http://") || open_url.starts_with("https://");
        let host_dismiss = Arc::clone(&self.host);

        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .flex_shrink_0();

        if has_src {
            actions = actions
                .child(
                    div()
                        .id("browser-cef-video-play-btn")
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .bg(ob.accent())
                        .hover(|s| s.bg(ob.accent_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xffffff))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.dismissed_download_banner = None;
                                this.host.start_video_download(
                                    tab_id,
                                    src_play.clone(),
                                    Some(fname_play.clone()),
                                    true,
                                );
                                cx.notify();
                                cx.stop_propagation();
                            }),
                        )
                        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(if is_zh { "▶ 下载并播放" } else { "▶ Play video" }),
                )
                .child(
                    div()
                        .id("browser-cef-video-download-btn")
                        .h(px(26.0))
                        .px(px(9.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(11.5))
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.dismissed_download_banner = None;
                                this.host.start_video_download(
                                    tab_id,
                                    src_dl.clone(),
                                    Some(fname_dl.clone()),
                                    false,
                                );
                                cx.notify();
                                cx.stop_propagation();
                            }),
                        )
                        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(openbot_browser_icon(
                            OpenBotBrowserIcon::Download,
                            12.0,
                            ob.text_secondary(),
                        ))
                        .child(if is_zh { "下载" } else { "Download" }),
                );
        }

        #[cfg(target_os = "macos")]
        if has_open_url {
            let wk_url = open_url.clone();
            actions = actions.child(
                div()
                    .id("browser-cef-video-wkwebview-btn")
                    .h(px(26.0))
                    .px(px(9.0))
                    .rounded(px(6.0))
                    .bg(if has_src { ob.bg_control() } else { ob.accent() })
                    .border_1()
                    .border_color(if has_src {
                        ob.border_hairline()
                    } else {
                        ob.accent()
                    })
                    .hover(|s| {
                        if has_src {
                            s.bg(ob.bg_control_hover())
                        } else {
                            s.bg(ob.accent_hover())
                        }
                    })
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.5))
                    .font_weight(if has_src {
                        FontWeight::NORMAL
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if has_src {
                        ob.text_primary()
                    } else {
                        rgb(0xffffff).into()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_, _, _, cx| {
                            cx.emit(CefEngineSurfaceEvent::SwitchToNativeWkWebView {
                                url: wk_url.clone(),
                            });
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(if is_zh { "原生引擎播放" } else { "Native WebKit" }),
            );
        }

        if has_open_url {
            actions = actions.child(
                div()
                    .id("browser-cef-video-external-btn")
                    .h(px(26.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.5))
                    .text_color(ob.text_secondary())
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = open_external_url_in_system_browser(&open_url_ext);
                        cx.stop_propagation();
                    })
                    .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::ExternalLink,
                        11.5,
                        ob.text_secondary(),
                    ))
                    .child(if is_zh { "系统浏览器" } else { "External" }),
            );
        }

        actions = actions.child(
            div()
                .id("browser-cef-video-dismiss-btn")
                .w(px(24.0))
                .h(px(24.0))
                .rounded(px(5.0))
                .hover(|s| s.bg(ob.bg_control_hover()))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    host_dismiss.dismiss_unsupported_video(tab_id);
                    cx.stop_propagation();
                })
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(openbot_browser_icon(
                    OpenBotBrowserIcon::CloseX,
                    11.5,
                    ob.text_muted(),
                )),
        );

        let subtitle = if has_src {
            if is_zh {
                format!(
                    "点击“下载并播放”会自动保存 {} 并用系统播放器打开",
                    info.filename
                )
            } else {
                format!(
                    "Saves {} to Downloads and opens in your native video player",
                    info.filename
                )
            }
        } else if cfg!(target_os = "macos") {
            if is_zh {
                "点击“原生引擎播放”可直接在内置原生播放器中播放此视频，或在系统浏览器打开"
                    .to_string()
            } else {
                "Click 'Native WebKit' to play inline with hardware H.264 decoding, or open externally"
                    .to_string()
            }
        } else if is_zh {
            "请点击“系统浏览器”打开以播放此 H.264/MP4 视频".to_string()
        } else {
            "Open in your system browser to play this H.264/MP4 video".to_string()
        };

        div()
            .id("browser-cef-unsupported-video-bar")
            .w_full()
            .px(px(11.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.accent())
            .shadow_md()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex_1()
                    .min_w(px(150.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .truncate()
                            .child(if is_zh {
                                "检测到无法在内置引擎直接播放的 MP4/H.264 视频"
                            } else {
                                "MP4/H.264 video requires external or native playback"
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(ob.text_secondary())
                            .truncate()
                            .child(subtitle),
                    ),
            )
            .child(actions)
            .into_any_element()
    }

    fn render_passkey_refused_bar(
        &self,
        info: &PasskeyRefusedInfo,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = self.palette.openbot_palette();
        let tab_id = self.tab_id;
        let host_dismiss = Arc::clone(&self.host);
        let open_url = info
            .opener_url
            .as_deref()
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            .or_else(|| {
                (info.page_url.starts_with("http://") || info.page_url.starts_with("https://"))
                    .then_some(info.page_url.as_str())
            })
            .or_else(|| {
                info.origin
                    .as_deref()
                    .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            })
            .map(ToString::to_string);

        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .flex_shrink_0();

        if let Some(ext_url) = open_url {
            actions = actions.child(
                div()
                    .id("browser-cef-passkey-open-external")
                    .h(px(26.0))
                    .px(px(10.0))
                    .rounded(px(6.0))
                    .bg(ob.accent())
                    .hover(|s| s.bg(ob.accent_hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xffffff))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = open_external_url_in_system_browser(&ext_url);
                        cx.stop_propagation();
                    })
                    .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::ExternalLink,
                        11.5,
                        rgb(0xffffff),
                    ))
                    .child(if is_zh {
                        "在系统浏览器中验证"
                    } else {
                        "Sign in in system browser"
                    }),
            );
        }

        actions = actions
            .child(
                div()
                    .id("browser-cef-passkey-import-cookies")
                    .h(px(26.0))
                    .px(px(9.0))
                    .rounded(px(6.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.5))
                    .text_color(ob.text_primary())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| {
                            cx.emit(CefEngineSurfaceEvent::ImportBrowserSignIn);
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(if is_zh {
                        "导入 Chrome 登录"
                    } else {
                        "Import Chrome sign-in"
                    }),
            )
            .child(
                div()
                    .id("browser-cef-passkey-dismiss")
                    .w(px(24.0))
                    .h(px(24.0))
                    .rounded(px(5.0))
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        host_dismiss.dismiss_passkey_refused(tab_id);
                        cx.stop_propagation();
                    })
                    .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::CloseX,
                        11.5,
                        ob.text_muted(),
                    )),
            );

        div()
            .id("browser-cef-passkey-refused-bar")
            .w_full()
            .px(px(11.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.accent())
            .shadow_md()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex_1()
                    .min_w(px(160.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .truncate()
                            .child(if is_zh {
                                "当前网站请求 Apple 通行密钥 (Passkey) 验证"
                            } else {
                                "This site requested Apple Passkey verification"
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(ob.text_secondary())
                            .child(if is_zh {
                                "macOS 限制未获 Apple 浏览器特权的应用调用 iCloud 通行密钥，已自动跳过等待避免卡住。请点击页面中的「试试其他方式」改用密码/验证码登录，或在系统浏览器验证后一键导入。"
                            } else {
                                "macOS restricts iCloud Keychain passkeys to Apple-entitled browsers; auto-cancelled to prevent hanging. Click 'Try another way' to use password/2FA, or sign in via system browser and import."
                            }),
                    ),
            )
            .child(actions)
            .into_any_element()
    }

    fn render_blocked_popup_bar(
        &self,
        popup_url: &str,
        count: u32,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = self.palette.openbot_palette();
        let tab_id = self.tab_id;
        let host_dismiss = Arc::clone(&self.host);
        let short = bot_browser::engine::host_display(popup_url)
            .map(|h| h.host)
            .unwrap_or_else(|| popup_url.to_string());
        let headline = if is_zh {
            if count > 1 {
                format!("已拦截 {count} 个弹出窗口（{short}）")
            } else {
                format!("已拦截弹出窗口（{short}）")
            }
        } else if count > 1 {
            format!("Blocked {count} pop-ups ({short})")
        } else {
            format!("Pop-up blocked ({short})")
        };

        div()
            .id("browser-cef-popup-blocked-bar")
            .w_full()
            .px(px(11.0))
            .py(px(7.0))
            .rounded(px(8.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.border_strong_hairline())
            .shadow_md()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(12.0))
                    .text_color(ob.text_primary())
                    .truncate()
                    .child(headline),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .flex_shrink_0()
                    .child(
                        div()
                            .id("browser-cef-popup-open-btn")
                            .h(px(26.0))
                            .px(px(10.0))
                            .rounded(px(6.0))
                            .bg(ob.accent())
                            .hover(|s| s.bg(ob.accent_hover()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xffffff))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_, _, _, cx| {
                                    cx.emit(CefEngineSurfaceEvent::OpenBlockedPopup { tab_id });
                                    cx.stop_propagation();
                                }),
                            )
                            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(if is_zh { "允许打开" } else { "Open" }),
                    )
                    .child(
                        div()
                            .id("browser-cef-popup-dismiss-btn")
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded(px(5.0))
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                host_dismiss.dismiss_blocked_popup(tab_id);
                                cx.stop_propagation();
                            })
                            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(openbot_browser_icon(
                                OpenBotBrowserIcon::CloseX,
                                11.5,
                                ob.text_muted(),
                            )),
                    ),
            )
            .into_any_element()
    }

    fn render_exec_download_bar(
        &self,
        pending: &PendingDownloadSave,
        is_zh: bool,
    ) -> AnyElement {
        let ob = self.palette.openbot_palette();
        let host_ok = Arc::clone(&self.host);
        let host_cancel = Arc::clone(&self.host);
        let tab_id = self.tab_id;
        let dl_id = pending.id;
        let size_note = pending
            .total_bytes
            .filter(|&b| b > 0)
            .map(|b| format!(" ({})", format_download_bytes(b)))
            .unwrap_or_default();
        let dir_label = format_download_dir_display("", &self.host.downloads_dir());

        div()
            .id("browser-cef-exec-download-bar")
            .w_full()
            .px(px(11.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.warning())
            .shadow_md()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex_1()
                    .min_w(px(140.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(openbot_browser_icon(
                        OpenBotBrowserIcon::TriangleAlert,
                        15.0,
                        ob.warning(),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .truncate()
                                    .child(if is_zh {
                                        format!("确认保存可执行文件 \"{}\"{size_note}？", pending.name)
                                    } else {
                                        format!("Keep executable file \"{}\"{size_note}?", pending.name)
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(ob.text_secondary())
                                    .truncate()
                                    .child(if is_zh {
                                        format!("将保存到 {dir_label}")
                                    } else {
                                        format!("Will save to {dir_label}")
                                    }),
                            ),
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
                            .id("browser-cef-exec-dl-cancel")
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
                            .text_size(px(11.5))
                            .text_color(ob.text_secondary())
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                host_cancel.answer_download_save(tab_id, dl_id, false);
                                cx.stop_propagation();
                            })
                            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(if is_zh { "取消" } else { "Discard" }),
                    )
                    .child(
                        div()
                            .id("browser-cef-exec-dl-keep")
                            .h(px(26.0))
                            .px(px(10.0))
                            .rounded(px(6.0))
                            .bg(ob.warning())
                            .hover(|s| s.opacity(0.9))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xffffff))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                host_ok.answer_download_save(tab_id, dl_id, true);
                                cx.stop_propagation();
                            })
                            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(if is_zh { "仍要保存" } else { "Save" }),
                    ),
            )
            .into_any_element()
    }

    fn render_download_status_bar(
        &self,
        dl: &DownloadFile,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = self.palette.openbot_palette();
        let fallback_dir = self.host.downloads_dir();
        let dir_display = format_download_dir_display(&dl.path, &fallback_dir);
        let dismiss_key = (dl.id.clone(), dl.state);

        let border_color = match dl.state {
            DownloadState::Pending => ob.accent(),
            DownloadState::Completed => ob.success(),
            DownloadState::Failed => ob.warning(),
        };

        let leading_icon = match dl.state {
            DownloadState::Pending => {
                openbot_browser_icon(OpenBotBrowserIcon::Download, 14.5, ob.accent())
            }
            DownloadState::Completed => {
                openbot_browser_icon(OpenBotBrowserIcon::Check, 14.5, ob.success())
            }
            DownloadState::Failed => {
                openbot_browser_icon(OpenBotBrowserIcon::TriangleAlert, 14.5, ob.warning())
            }
        };

        let headline = match dl.state {
            DownloadState::Pending => {
                let progress_str = match dl.total_bytes.filter(|&t| t > 0) {
                    Some(tot) => format!(
                        "{} / {}",
                        format_download_bytes(dl.bytes),
                        format_download_bytes(tot)
                    ),
                    None if dl.bytes > 0 => format_download_bytes(dl.bytes),
                    None => String::new(),
                };
                if is_zh {
                    if progress_str.is_empty() {
                        format!("正在下载 {}", dl.name)
                    } else {
                        format!("正在下载 {} ({progress_str})", dl.name)
                    }
                } else if progress_str.is_empty() {
                    format!("Downloading {}", dl.name)
                } else {
                    format!("Downloading {} ({progress_str})", dl.name)
                }
            }
            DownloadState::Completed => {
                let sz = format_download_bytes(dl.bytes);
                if is_zh {
                    format!("已下载 {} ({sz})", dl.name)
                } else {
                    format!("Downloaded {} ({sz})", dl.name)
                }
            }
            DownloadState::Failed => {
                let reason = format_download_error_text(dl.error.as_deref(), is_zh);
                if is_zh {
                    format!("{} · {reason}", dl.name)
                } else {
                    format!("{} — {reason}", dl.name)
                }
            }
        };

        let subline = match dl.state {
            DownloadState::Pending => if is_zh {
                format!("保存位置：{dir_display}")
            } else {
                format!("Saving to {dir_display}")
            },
            DownloadState::Completed => if is_zh {
                format!("位置：{dir_display}/{}", dl.name)
            } else {
                format!("Saved in {dir_display}/{}", dl.name)
            },
            DownloadState::Failed => if is_zh {
                format!("目标目录：{dir_display}")
            } else {
                format!("Target folder: {dir_display}")
            },
        };

        let mut actions = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .flex_shrink_0();

        if dl.state == DownloadState::Completed && !dl.path.trim().is_empty() {
            let open_path = std::path::PathBuf::from(&dl.path);
            let reveal_path = open_path.clone();
            let reveal_label = if cfg!(target_os = "macos") {
                if is_zh { "在访达中显示" } else { "Show in Finder" }
            } else if cfg!(target_os = "windows") {
                if is_zh { "打开所在位置" } else { "Show in Explorer" }
            } else if is_zh {
                "打开文件夹"
            } else {
                "Show in folder"
            };
            actions = actions
                .child(
                    div()
                        .id("browser-cef-dl-open-btn")
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .bg(ob.accent())
                        .hover(|s| s.bg(ob.accent_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xffffff))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            open_path_with_os(&open_path, false);
                            cx.stop_propagation();
                        })
                        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(if is_zh { "打开" } else { "Open" }),
                )
                .child(
                    div()
                        .id("browser-cef-dl-reveal-btn")
                        .h(px(26.0))
                        .px(px(9.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(11.5))
                        .text_color(ob.text_primary())
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            open_path_with_os(&reveal_path, true);
                            cx.stop_propagation();
                        })
                        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(openbot_browser_icon(
                            OpenBotBrowserIcon::Folder,
                            12.0,
                            ob.text_secondary(),
                        ))
                        .child(reveal_label),
                );
        }

        actions = actions.child(
            div()
                .id("browser-cef-dl-dismiss-btn")
                .w(px(24.0))
                .h(px(24.0))
                .rounded(px(5.0))
                .hover(|s| s.bg(ob.bg_control_hover()))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.dismissed_download_banner = Some(dismiss_key.clone());
                        cx.notify();
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(openbot_browser_icon(
                    OpenBotBrowserIcon::CloseX,
                    11.5,
                    ob.text_muted(),
                )),
        );

        let progress_frac = if dl.state == DownloadState::Pending {
            let frac = match dl.total_bytes.filter(|&t| t > 0) {
                Some(tot) => ((dl.bytes as f32) / (tot as f32)).clamp(0.05, 1.0),
                None => 0.35,
            };
            Some(frac)
        } else {
            None
        };

        div()
            .id("browser-cef-download-bar")
            .w_full()
            .px(px(11.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(border_color)
            .shadow_md()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(140.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(leading_icon)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_primary())
                                            .truncate()
                                            .child(headline),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(ob.text_secondary())
                                            .truncate()
                                            .child(subline),
                                    ),
                            ),
                    )
                    .child(actions),
            )
            .when_some(progress_frac, |card, frac| {
                card.child(
                    div()
                        .w_full()
                        .h(px(3.0))
                        .rounded(px(1.5))
                        .overflow_hidden()
                        .bg(ob.bg_control_hover())
                        .child(
                            div()
                                .w(relative(frac))
                                .h(px(3.0))
                                .rounded(px(1.5))
                                .bg(ob.accent()),
                        ),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_page_context_menu(
        &self,
        info: &PageContextMenu,
        can_back: bool,
        can_fwd: bool,
        page_url: &str,
        bounds: Option<Bounds<Pixels>>,
        device: Option<&Device>,
        tab_viewport_pt: Option<(f32, f32)>,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = self.palette.openbot_palette();
        let tab_id = self.tab_id;
        let menu_id = info.id;
        let can_open_page = is_http_or_https_url(page_url);
        let mut has_prev_section = false;

        let mut card = div()
            .id("browser-page-context-menu")
            .w(px(CEF_PAGE_CONTEXT_MENU_WIDTH_PX))
            .p(px(4.0))
            .rounded(px(9.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.border_strong_hairline())
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(1.0))
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation());

        // 1. Link actions (top priority whenever right-clicking a hyperlink, matching Chrome/Safari)
        if let Some(link) = info.link_url.clone() {
            let link_is_http = is_http_or_https_url(&link);
            let l_fg = link.clone();
            let l_bg = link.clone();
            let l_ext = link.clone();
            let l_copy = link;
            card = card
                .child(cef_ctx_menu_row(
                    "ctx-open-link",
                    if is_zh {
                        "在新标签页中打开链接"
                    } else {
                        "Open link in new tab"
                    },
                    Some(OpenBotBrowserIcon::Plus),
                    link_is_http,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        this.host.run_context_menu_action(tab_id, menu_id, None);
                        cx.emit(CefEngineSurfaceEvent::OpenUrlInNewTab {
                            url: l_fg.clone(),
                            background: false,
                        });
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
                .child(cef_ctx_menu_row(
                    "ctx-open-link-bg",
                    if is_zh {
                        "在后台标签页中打开链接"
                    } else {
                        "Open link in background tab"
                    },
                    Some(OpenBotBrowserIcon::Ungroup),
                    link_is_http,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        this.host.run_context_menu_action(tab_id, menu_id, None);
                        cx.emit(CefEngineSurfaceEvent::OpenUrlInNewTab {
                            url: l_bg.clone(),
                            background: true,
                        });
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
                .child(cef_ctx_menu_row(
                    "ctx-ext-link",
                    if is_zh {
                        "在系统浏览器中打开链接"
                    } else {
                        "Open link in system browser"
                    },
                    Some(OpenBotBrowserIcon::ExternalLink),
                    link_is_http,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        this.host.run_context_menu_action(tab_id, menu_id, None);
                        let _ = open_external_url_in_system_browser(&l_ext);
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
                .child(cef_ctx_menu_row(
                    "ctx-copy-link",
                    if is_zh {
                        "复制链接地址"
                    } else {
                        "Copy link address"
                    },
                    Some(OpenBotBrowserIcon::Copy),
                    true,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        this.host.run_context_menu_action(tab_id, menu_id, None);
                        cx.write_to_clipboard(ClipboardItem::new_string(l_copy.clone()));
                        cx.emit(CefEngineSurfaceEvent::StatusToast {
                            zh: "已复制链接",
                            en: "Link copied",
                        });
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ));
            has_prev_section = true;
        }

        // 2. Image actions
        if info.is_image {
            if let Some(src) = info.src_url.clone() {
                if has_prev_section {
                    card = card.child(cef_ctx_menu_divider(&ob));
                }
                let src_is_http = is_http_or_https_url(&src);
                let s_open = src.clone();
                let s_save = src.clone();
                let s_copy = src;
                card = card
                    .child(cef_ctx_menu_row(
                        "ctx-open-img",
                        if is_zh {
                            "在新标签页中打开图片"
                        } else {
                            "Open image in new tab"
                        },
                        Some(OpenBotBrowserIcon::Plus),
                        src_is_http,
                        false,
                        &ob,
                        cx.listener(move |this, _, _, cx| {
                            this.host.run_context_menu_action(tab_id, menu_id, None);
                            cx.emit(CefEngineSurfaceEvent::OpenUrlInNewTab {
                                url: s_open.clone(),
                                background: false,
                            });
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    ))
                    .child(cef_ctx_menu_row(
                        "ctx-save-img",
                        if is_zh {
                            "图片另存为…"
                        } else {
                            "Save image as…"
                        },
                        Some(OpenBotBrowserIcon::Download),
                        src_is_http,
                        false,
                        &ob,
                        cx.listener(move |this, _, _, cx| {
                            this.host.run_context_menu_action(
                                tab_id,
                                menu_id,
                                Some(ContextMenuCommand::SaveImage {
                                    url: s_save.clone(),
                                }),
                            );
                            cx.emit(CefEngineSurfaceEvent::StatusToast {
                                zh: "正在保存图片…",
                                en: "Saving image…",
                            });
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    ))
                    .child(cef_ctx_menu_row(
                        "ctx-copy-img",
                        if is_zh { "复制图片" } else { "Copy image" },
                        Some(OpenBotBrowserIcon::Copy),
                        info.has_image_contents,
                        false,
                        &ob,
                        cx.listener(move |this, _, _, cx| {
                            this.host.run_context_menu_action(
                                tab_id,
                                menu_id,
                                Some(ContextMenuCommand::CopyImage),
                            );
                            cx.emit(CefEngineSurfaceEvent::StatusToast {
                                zh: "已复制图片",
                                en: "Image copied",
                            });
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    ))
                    .child(cef_ctx_menu_row(
                        "ctx-copy-img-url",
                        if is_zh {
                            "复制图片地址"
                        } else {
                            "Copy image address"
                        },
                        Some(OpenBotBrowserIcon::ExternalLink),
                        true,
                        false,
                        &ob,
                        cx.listener(move |this, _, _, cx| {
                            this.host.run_context_menu_action(tab_id, menu_id, None);
                            cx.write_to_clipboard(ClipboardItem::new_string(s_copy.clone()));
                            cx.emit(CefEngineSurfaceEvent::StatusToast {
                                zh: "已复制图片链接",
                                en: "Image link copied",
                            });
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    ));
                has_prev_section = true;
            }
        }

        // 3. Spellcheck suggestions (editable fields)
        if info.is_editable && (!info.suggestions.is_empty() || info.misspelled_word.is_some()) {
            if has_prev_section {
                card = card.child(cef_ctx_menu_divider(&ob));
            }
            for (idx, word) in info.suggestions.iter().take(5).enumerate() {
                let w = word.clone();
                card = card.child(cef_ctx_menu_row(
                    SharedString::from(format!("ctx-spell-{idx}")),
                    word.as_str(),
                    None,
                    true,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        this.host.run_context_menu_action(
                            tab_id,
                            menu_id,
                            Some(ContextMenuCommand::ReplaceMisspelling { word: w.clone() }),
                        );
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ));
            }
            if let Some(word) = info.misspelled_word.clone() {
                let add_label = if is_zh {
                    "添加到词典"
                } else {
                    "Add to dictionary"
                };
                card = card.child(cef_ctx_menu_row(
                    "ctx-spell-add",
                    add_label,
                    Some(OpenBotBrowserIcon::Plus),
                    true,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        this.host.run_context_menu_action(
                            tab_id,
                            menu_id,
                            Some(ContextMenuCommand::AddToDictionary { word: word.clone() }),
                        );
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ));
            }
            has_prev_section = true;
        }

        // 4. Editable or text selection actions
        if info.is_editable {
            if has_prev_section {
                card = card.child(cef_ctx_menu_divider(&ob));
            }
            card = card
                .child(cef_ctx_menu_row(
                    "ctx-cut",
                    if is_zh { "剪切" } else { "Cut" },
                    None,
                    info.can_cut,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        this.host.run_context_menu_action(
                            tab_id,
                            menu_id,
                            Some(ContextMenuCommand::CutToHost),
                        );
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
                .child(cef_ctx_menu_row(
                    "ctx-copy",
                    if is_zh { "复制" } else { "Copy" },
                    Some(OpenBotBrowserIcon::Copy),
                    info.can_copy,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        this.host.run_context_menu_action(
                            tab_id,
                            menu_id,
                            Some(ContextMenuCommand::CopyToHost),
                        );
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
                .child(cef_ctx_menu_row(
                    "ctx-paste",
                    if is_zh { "粘贴" } else { "Paste" },
                    None,
                    true,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(clip) = cx.read_from_clipboard().and_then(|i| i.text()) {
                            this.host.run_context_menu_action(tab_id, menu_id, None);
                            this.host.paste_text(tab_id, clip);
                        } else {
                            this.host.run_context_menu_action(
                                tab_id,
                                menu_id,
                                Some(ContextMenuCommand::Paste),
                            );
                        }
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
                .child(cef_ctx_menu_row(
                    "ctx-paste-plain",
                    if is_zh {
                        "粘贴为纯文本"
                    } else {
                        "Paste as plain text"
                    },
                    None,
                    true,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(clip) = cx.read_from_clipboard().and_then(|i| i.text()) {
                            this.host.run_context_menu_action(tab_id, menu_id, None);
                            this.host.paste_text(tab_id, clip);
                        } else {
                            this.host.run_context_menu_action(
                                tab_id,
                                menu_id,
                                Some(ContextMenuCommand::PastePlain),
                            );
                        }
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
                .child(cef_ctx_menu_row(
                    "ctx-select-all",
                    if is_zh { "全选" } else { "Select all" },
                    None,
                    info.can_select_all,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        this.host.run_context_menu_action(
                            tab_id,
                            menu_id,
                            Some(ContextMenuCommand::SelectAll),
                        );
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ));
            has_prev_section = true;
        } else if !info.selection_text.trim().is_empty() {
            if has_prev_section {
                card = card.child(cef_ctx_menu_divider(&ob));
            }
            let sel_copy = info.selection_text.clone();
            let use_host_copy = info.can_copy && sel_copy.chars().count() >= 512;
            let sel_search = info.selection_text.trim().to_string();
            let search_label = format_selection_search_label(&sel_search, is_zh);
            card = card
                .child(cef_ctx_menu_row(
                    "ctx-copy-sel",
                    if is_zh { "复制" } else { "Copy" },
                    Some(OpenBotBrowserIcon::Copy),
                    true,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(sel_copy.clone()));
                        let cmd = use_host_copy.then_some(ContextMenuCommand::CopyToHost);
                        this.host.run_context_menu_action(tab_id, menu_id, cmd);
                        cx.emit(CefEngineSurfaceEvent::StatusToast {
                            zh: "已复制内容",
                            en: "Copied",
                        });
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
                .child(cef_ctx_menu_row(
                    "ctx-search-sel",
                    &search_label,
                    Some(OpenBotBrowserIcon::Search),
                    true,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        this.host.run_context_menu_action(tab_id, menu_id, None);
                        let search_url = browser_search_url(&sel_search);
                        cx.emit(CefEngineSurfaceEvent::OpenUrlInNewTab {
                            url: search_url,
                            background: false,
                        });
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ));
            has_prev_section = true;
        }

        // 5. Navigation & Page actions
        if has_prev_section {
            card = card.child(cef_ctx_menu_divider(&ob));
        }
        card = card
            .child(cef_ctx_menu_row(
                "ctx-back",
                if is_zh { "后退" } else { "Back" },
                Some(OpenBotBrowserIcon::ChevronLeft),
                can_back,
                false,
                &ob,
                cx.listener(move |this, _, _, cx| {
                    this.host.run_context_menu_action(
                        tab_id,
                        menu_id,
                        Some(ContextMenuCommand::Back),
                    );
                    cx.notify();
                    cx.stop_propagation();
                }),
            ))
            .child(cef_ctx_menu_row(
                "ctx-forward",
                if is_zh { "前进" } else { "Forward" },
                Some(OpenBotBrowserIcon::ChevronRight),
                can_fwd,
                false,
                &ob,
                cx.listener(move |this, _, _, cx| {
                    this.host.run_context_menu_action(
                        tab_id,
                        menu_id,
                        Some(ContextMenuCommand::Forward),
                    );
                    cx.notify();
                    cx.stop_propagation();
                }),
            ))
            .child(cef_ctx_menu_row(
                "ctx-reload",
                if is_zh { "重新加载" } else { "Reload" },
                Some(OpenBotBrowserIcon::Reload),
                true,
                false,
                &ob,
                cx.listener(move |this, _, _, cx| {
                    this.host.run_context_menu_action(tab_id, menu_id, None);
                    cx.emit(CefEngineSurfaceEvent::ReloadRequested { hard: false });
                    cx.notify();
                    cx.stop_propagation();
                }),
            ))
            .child(cef_ctx_menu_row(
                "ctx-hard-reload",
                if is_zh {
                    "强制重新加载"
                } else {
                    "Hard reload"
                },
                Some(OpenBotBrowserIcon::RotateCw),
                true,
                false,
                &ob,
                cx.listener(move |this, _, _, cx| {
                    this.host.run_context_menu_action(tab_id, menu_id, None);
                    cx.emit(CefEngineSurfaceEvent::ReloadRequested { hard: true });
                    cx.notify();
                    cx.stop_propagation();
                }),
            ));

        if can_open_page {
            let page_copy = page_url.to_string();
            let page_ext = page_url.to_string();
            card = card
                .child(cef_ctx_menu_divider(&ob))
                .child(cef_ctx_menu_row(
                    "ctx-copy-page-url",
                    if is_zh {
                        "复制页面地址"
                    } else {
                        "Copy page address"
                    },
                    Some(OpenBotBrowserIcon::Copy),
                    true,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        this.host.run_context_menu_action(tab_id, menu_id, None);
                        cx.write_to_clipboard(ClipboardItem::new_string(page_copy.clone()));
                        cx.emit(CefEngineSurfaceEvent::StatusToast {
                            zh: "已复制页面链接",
                            en: "Page link copied",
                        });
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ))
                .child(cef_ctx_menu_row(
                    "ctx-open-page",
                    if is_zh {
                        "在系统浏览器中打开页面"
                    } else {
                        "Open page in system browser"
                    },
                    Some(OpenBotBrowserIcon::ExternalLink),
                    true,
                    false,
                    &ob,
                    cx.listener(move |this, _, _, cx| {
                        this.host.run_context_menu_action(tab_id, menu_id, None);
                        let _ = open_external_url_in_system_browser(&page_ext);
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ));
        }

        // 6. Extension context menu items
        for (g_idx, group) in info.extensions.iter().enumerate() {
            if group.items.is_empty() {
                continue;
            }
            card = card.child(cef_ctx_menu_divider(&ob));
            let mut flat_idx = 0usize;
            card = append_extension_menu_items(
                card,
                &group.ext_id,
                &group.items,
                g_idx,
                &mut flat_idx,
                tab_id,
                menu_id,
                &ob,
                cx,
            );
        }

        let surface_size = bounds
            .map(|b| (f32::from(b.size.width), f32::from(b.size.height)))
            .unwrap_or((480.0, 560.0));
        let est_h = estimate_cef_context_menu_height(info, page_url);
        let (left_px, top_px, max_h) = project_cef_context_menu_position(
            info.x as f32,
            info.y as f32,
            surface_size,
            device,
            self.frame_pixel_size,
            tab_viewport_pt,
            CEF_PAGE_CONTEXT_MENU_WIDTH_PX,
            est_h,
        );

        let dev_for_rdown = device.cloned();
        let dev_for_rup = device.cloned();

        div()
            .id("browser-page-ctx-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.host.run_context_menu_action(tab_id, menu_id, None);
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, _, cx| {
                    this.host.run_context_menu_action(tab_id, menu_id, None);
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    this.host.run_context_menu_action(tab_id, menu_id, None);
                    if this.interactive_enabled {
                        this.last_pointer_down_pos = Some(ev.position);
                        this.focus_handle.focus(window);
                        if let Some(b) = *this.viewport_bounds.lock() {
                            let (x, y) = map_point_cef_surface_with_frame(
                                ev.position,
                                b,
                                dev_for_rdown.as_ref(),
                                this.frame_pixel_size,
                                tab_viewport_pt,
                            );
                            let mods = gpui_modifiers_to_cef_bits(ev.modifiers);
                            let bit = pointer_btn_bit(PointerBtn::Secondary);
                            if (this.pressed_buttons_mask & bit) != 0 {
                                this.host.send_mouse_button(
                                    tab_id,
                                    x,
                                    y,
                                    PointerBtn::Secondary,
                                    true,
                                    1,
                                    mods,
                                );
                            }
                            this.pressed_buttons_mask |= bit;
                            this.host.send_mouse_button(
                                tab_id,
                                x,
                                y,
                                PointerBtn::Secondary,
                                false,
                                ev.click_count.max(1) as u32,
                                mods,
                            );
                        }
                    }
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseUpEvent, _, cx| {
                    let bit = pointer_btn_bit(PointerBtn::Secondary);
                    if (this.pressed_buttons_mask & bit) != 0 {
                        this.pressed_buttons_mask &= !bit;
                        if this.interactive_enabled {
                            if let Some(b) = *this.viewport_bounds.lock() {
                                let (x, y) = map_point_cef_surface_with_frame(
                                    ev.position,
                                    b,
                                    dev_for_rup.as_ref(),
                                    this.frame_pixel_size,
                                    tab_viewport_pt,
                                );
                                let mods = gpui_modifiers_to_cef_bits(ev.modifiers);
                                this.host.send_mouse_button(
                                    tab_id,
                                    x,
                                    y,
                                    PointerBtn::Secondary,
                                    true,
                                    ev.click_count.max(1) as u32,
                                    mods,
                                );
                            }
                        }
                    }
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .absolute()
                    .left(px(left_px))
                    .top(px(top_px))
                    .max_h(px(max_h))
                    .child(card.max_h(px(max_h)).overflow_y_scroll()),
            )
            .into_any_element()
    }
}

fn cef_ctx_menu_divider(ob: &crate::theme::openbot_palette::OpenBotPalette) -> Div {
    div()
        .w_full()
        .h(px(1.0))
        .my(px(4.0))
        .bg(ob.border_hairline())
}

fn cef_ctx_menu_row(
    id: impl Into<ElementId>,
    label: &str,
    icon: Option<OpenBotBrowserIcon>,
    enabled: bool,
    checked: bool,
    ob: &crate::theme::openbot_palette::OpenBotPalette,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let fg = if !enabled {
        ob.text_dim()
    } else {
        ob.text_primary()
    };
    let icon_fg = if !enabled {
        ob.text_dim()
    } else {
        ob.text_muted()
    };
    let hover_bg = if enabled {
        ob.hover()
    } else {
        Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }
    };
    let mut row = div()
        .id(id)
        .w_full()
        .h(px(28.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .text_size(px(12.5))
        .text_color(fg)
        .hover(move |s| s.bg(hover_bg))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .flex_1()
                .min_w(px(0.0))
                .when_some(icon, |el, ic| {
                    el.child(openbot_browser_icon(ic, 13.0, icon_fg))
                })
                .child(div().flex_1().min_w(px(0.0)).truncate().child(label.to_string())),
        );
    if checked {
        row = row.child(
            div()
                .flex_shrink_0()
                .text_size(px(11.0))
                .text_color(ob.accent_text())
                .child("✓"),
        );
    }
    if enabled {
        row = row
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, on_click)
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    }
    row
}

#[allow(clippy::too_many_arguments)]
fn append_extension_menu_items(
    mut card: Stateful<Div>,
    ext_id: &str,
    items: &[ExtensionMenuItem],
    group_idx: usize,
    flat_idx: &mut usize,
    tab_id: u64,
    menu_id: u64,
    ob: &crate::theme::openbot_palette::OpenBotPalette,
    cx: &mut Context<CefEngineSurface>,
) -> Stateful<Div> {
    for item in items {
        if *flat_idx >= 12 {
            break;
        }
        if item.kind == ExtensionMenuItemKind::Separator {
            card = card.child(cef_ctx_menu_divider(ob));
            continue;
        }
        if !item.children.is_empty() {
            card = append_extension_menu_items(
                card,
                ext_id,
                &item.children,
                group_idx,
                flat_idx,
                tab_id,
                menu_id,
                ob,
                cx,
            );
            continue;
        }
        let idx = *flat_idx;
        *flat_idx += 1;
        let eid = ext_id.to_string();
        let iid = item.id.clone();
        let checked = matches!(
            item.kind,
            ExtensionMenuItemKind::Checkbox | ExtensionMenuItemKind::Radio
        ) && item.checked;
        card = card.child(cef_ctx_menu_row(
            SharedString::from(format!("ctx-ext-{group_idx}-{idx}")),
            item.title.as_str(),
            None,
            item.enabled,
            checked,
            ob,
            cx.listener(move |this, _, _, cx| {
                this.host.run_context_menu_action(
                    tab_id,
                    menu_id,
                    Some(ContextMenuCommand::ExtensionItem {
                        ext_id: eid.clone(),
                        item_id: iid.clone(),
                    }),
                );
                cx.notify();
                cx.stop_propagation();
            }),
        ));
    }
    card
}

impl Focusable for CefEngineSurface {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn slice_utf16_range(s: &str, range_utf16: std::ops::Range<usize>) -> String {
    let mut u16_off = 0usize;
    let mut start_b = s.len();
    let mut end_b = s.len();
    for (b_idx, ch) in s.char_indices() {
        if u16_off >= range_utf16.start && start_b == s.len() {
            start_b = b_idx;
        }
        if u16_off >= range_utf16.end && end_b == s.len() {
            end_b = b_idx;
            break;
        }
        u16_off += ch.len_utf16();
    }
    if u16_off >= range_utf16.start && start_b == s.len() {
        start_b = s.len();
    }
    end_b = end_b.max(start_b);
    s.get(start_b..end_b).unwrap_or("").to_string()
}

pub(crate) fn clamp_browser_ime_anchor(
    last_click: Option<Point<Pixels>>,
    element_bounds: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let fallback_x = element_bounds.origin.x + px(48.0).min(element_bounds.size.width / 2.0);
    let fallback_y = element_bounds.origin.y + px(48.0).min(element_bounds.size.height / 2.0);
    let (x, y) = if let Some(click) = last_click {
        let min_x = element_bounds.origin.x + px(8.0).min(element_bounds.size.width / 2.0);
        let max_x = (element_bounds.origin.x + element_bounds.size.width - px(24.0)).max(min_x);
        let min_y = element_bounds.origin.y + px(8.0).min(element_bounds.size.height / 2.0);
        let max_y = (element_bounds.origin.y + element_bounds.size.height - px(28.0)).max(min_y);
        (
            click.x.max(min_x).min(max_x),
            (click.y - px(10.0)).max(min_y).min(max_y),
        )
    } else {
        (fallback_x, fallback_y)
    };
    Bounds::new(point(x, y), size(px(2.0), px(20.0)))
}

fn clamp_ime_utf16_selection(
    utf16_len: usize,
    requested: Option<std::ops::Range<usize>>,
) -> std::ops::Range<usize> {
    match requested {
        Some(r) => {
            let start = r.start.min(utf16_len);
            let end = r.end.min(utf16_len).max(start);
            start..end
        }
        None => utf16_len..utf16_len,
    }
}

impl CefEngineSurface {
    /// Returns the UTF-16 slice of active IME preedit text (delegated to by `EntityInputHandler`).
    pub fn ime_text_for_range(&self, range_utf16: std::ops::Range<usize>) -> Option<String> {
        let pre = self.ime_preedit.as_deref().unwrap_or("");
        Some(slice_utf16_range(pre, range_utf16))
    }

    /// Returns the active UTF-16 selection range inside the IME preedit string.
    pub fn ime_selected_text_range(&self) -> Option<UTF16Selection> {
        let len = self
            .ime_preedit
            .as_deref()
            .map_or(0, |s| s.encode_utf16().count());
        let range = clamp_ime_utf16_selection(len, self.ime_selected_range.clone());
        Some(UTF16Selection {
            range,
            reversed: false,
        })
    }

    /// Returns the UTF-16 marked range while IME composition is active.
    pub fn ime_marked_text_range(&self) -> Option<std::ops::Range<usize>> {
        self.ime_preedit
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| 0..s.encode_utf16().count())
    }

    /// Commits and clears any active IME preedit text when OS IME unmarks composition.
    pub fn ime_unmark_text(&mut self, cx: &mut Context<Self>) {
        self.ime_selected_range = None;
        if let Some(p) = self.ime_preedit.take().filter(|s| !s.is_empty()) {
            if self.interactive_enabled {
                let now = Instant::now();
                self.last_user_input_at = now;
                self.last_ime_commit_at = Some(now);
                self.host.send_ime(self.tab_id, Some(p), None);
            }
            cx.notify();
        }
    }

    /// Commits IME/text input (or cancels an active composition on empty commit) into CEF.
    pub fn ime_replace_text_in_range(&mut self, text: &str, cx: &mut Context<Self>) {
        let was_composing = self.ime_preedit.take().is_some_and(|p| !p.is_empty());
        self.ime_selected_range = None;
        if !self.interactive_enabled {
            return;
        }
        let now = Instant::now();
        self.last_user_input_at = now;
        if text.is_empty() {
            if was_composing {
                self.last_ime_commit_at = Some(now);
                self.host.send_ime(self.tab_id, None, Some(String::new()));
                cx.notify();
            }
            return;
        }
        if was_composing || text.chars().count() > 1 || !text.is_ascii() {
            self.last_ime_commit_at = Some(now);
            self.host
                .send_ime(self.tab_id, Some(text.to_string()), None);
        } else {
            self.last_ime_commit_at = None;
            let mods = self.last_plain_key_mods;
            self.last_plain_key_mods = 0;
            self.host
                .send_key(self.tab_id, true, Some(text.to_string()), None, mods);
        }
        cx.notify();
    }

    /// Updates or cancels active IME marked preedit text and forwards UTF-16 selection range to CEF.
    pub fn ime_replace_and_mark_text_in_range(
        &mut self,
        new_text: &str,
        new_selected_range_utf16: Option<std::ops::Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        if !self.interactive_enabled {
            self.ime_preedit = None;
            self.ime_selected_range = None;
            return;
        }
        let now = Instant::now();
        self.last_user_input_at = now;
        if new_text.is_empty() {
            self.ime_preedit = None;
            self.ime_selected_range = None;
            self.last_ime_commit_at = Some(now);
            self.host.send_ime(self.tab_id, None, Some(String::new()));
        } else {
            let utf16_len = new_text.encode_utf16().count();
            let sel = clamp_ime_utf16_selection(utf16_len, new_selected_range_utf16);
            self.ime_preedit = Some(new_text.to_string());
            self.ime_selected_range = Some(sel.clone());
            self.last_ime_commit_at = None;
            self.host.send_ime_with_selection(
                self.tab_id,
                None,
                Some(new_text.to_string()),
                Some((
                    sel.start.min(u32::MAX as usize) as u32,
                    sel.end.min(u32::MAX as usize) as u32,
                )),
            );
        }
        cx.notify();
    }

    /// Computes the viewport-clamped OS IME candidate anchor rectangle for this browser surface.
    pub fn ime_bounds_for_range(&self, element_bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        clamp_browser_ime_anchor(self.last_pointer_down_pos, element_bounds)
    }
}

impl EntityInputHandler for CefEngineSurface {
    fn text_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        _: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        self.ime_text_for_range(range_utf16)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        self.ime_selected_text_range()
    }

    fn marked_text_range(
        &self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        self.ime_marked_text_range()
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.ime_unmark_text(cx);
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_replace_text_in_range(text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<std::ops::Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_replace_and_mark_text_in_range(new_text, new_selected_range_utf16, cx);
    }

    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        element_bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(self.ime_bounds_for_range(element_bounds))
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

struct CefSurfaceInputHandler {
    inner: ElementInputHandler<CefEngineSurface>,
    disable_press_and_hold: bool,
}

impl CefSurfaceInputHandler {
    fn new(inner: ElementInputHandler<CefEngineSurface>, disable_press_and_hold: bool) -> Self {
        Self {
            inner,
            disable_press_and_hold,
        }
    }
}

impl InputHandler for CefSurfaceInputHandler {
    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<UTF16Selection> {
        self.inner
            .selected_text_range(ignore_disabled_input, window, cx)
    }

    fn marked_text_range(
        &mut self,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<std::ops::Range<usize>> {
        self.inner.marked_text_range(window, cx)
    }

    fn text_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        adjusted_range: &mut Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        self.inner
            .text_for_range(range_utf16, adjusted_range, window, cx)
    }

    fn replace_text_in_range(
        &mut self,
        replacement_range: Option<std::ops::Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut App,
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
        cx: &mut App,
    ) {
        self.inner.replace_and_mark_text_in_range(
            range_utf16,
            new_text,
            new_selected_range,
            window,
            cx,
        );
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut App) {
        self.inner.unmark_text(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        self.inner.bounds_for_range(range_utf16, window, cx)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<usize> {
        self.inner.character_index_for_point(point, window, cx)
    }

    fn apple_press_and_hold_enabled(&mut self) -> bool {
        !self.disable_press_and_hold
    }
}

impl Render for CefEngineSurface {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let was_vsync_frame_notify = self.pending_vsync_notify_at.take().is_some();
        if was_vsync_frame_notify {
            if let Some(prev_at) = self.last_render_vsync_at {
                let dt = now.saturating_duration_since(prev_at);
                if self.direct_game_input
                    && dt >= HIGH_REFRESH_VSYNC_MIN_INTERVAL
                    && dt <= HIGH_REFRESH_VSYNC_MAX_INTERVAL
                {
                    self.high_refresh_vsync_streak =
                        self.high_refresh_vsync_streak.saturating_add(1);
                    if self.high_refresh_vsync_streak >= 3 && self.display_refresh_fps < 120 {
                        self.display_refresh_fps = 120;
                        self.sync_host_frame_rate();
                    }
                } else if dt > Duration::from_millis(12) {
                    self.high_refresh_vsync_streak = 0;
                }
            }
            self.last_render_vsync_at = Some(now);
        }

        let (_, prev_frame) = self.sync_latest_frame_inner();
        if let Some(prev) = prev_frame {
            crate::ui::defer_drop_exclusive_images(window, [prev]);
        }

        // If a newer frame arrived while syncing this paint, schedule exactly one next-vsync
        // animation frame directly on the compositor (0.00 Hz when idle, zero stacked notifies).
        if self.visible && self.has_newer_surface_frame() && !self.is_vsync_notify_pending() {
            self.pending_vsync_notify_at = Some(now);
            window.request_animation_frame();
        }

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
            EngineStatus::Connecting if !self.has_displayed_frame() => {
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
        let ime_focus_handle = self.focus_handle.clone();
        let interactive_for_ime = self.interactive_enabled;
        let disable_press_and_hold = self.direct_game_input;
        let scale_factor = window.scale_factor();

        let fallback_opt = self.fallback_preview.clone();
        let last_bounds = *self.viewport_bounds.lock();
        let fit_mode = match last_bounds {
            Some(bounds) if !self.frame_matches_bounds_aspect(bounds) => ObjectFit::Contain,
            _ => ObjectFit::Fill,
        };
        let effective_fit = if device.is_some() {
            ObjectFit::Fill
        } else {
            fit_mode
        };
        #[cfg(target_os = "macos")]
        let active_frame_elem: Option<AnyElement> =
            if let Some(surface_src) = self.rendered_surface.clone() {
                Some(
                    gpui::surface(surface_src)
                        .size_full()
                        .object_fit(effective_fit)
                        .into_any_element(),
                )
            } else {
                self.rendered_frame.clone().map(|render_img| {
                    img(render_img)
                        .size_full()
                        .object_fit(effective_fit)
                        .into_any_element()
                })
            };
        #[cfg(not(target_os = "macos"))]
        let active_frame_elem: Option<AnyElement> = self.rendered_frame.clone().map(|render_img| {
            img(render_img)
                .size_full()
                .object_fit(effective_fit)
                .into_any_element()
        });

        let page_content: AnyElement = if let Some(frame_elem) = active_frame_elem {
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
                            .child(frame_elem),
                    )
                    .into_any_element()
            } else {
                frame_elem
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
        let dev_for_ctx = device.clone();
        let dev_for_wheel = device;

        let health_report = self.host.tab_health(self.tab_id);
        let tab_missing = tab_snap.is_none() && status.is_ready();
        let tab_viewport_pt = tab_snap.as_ref().map(|t| t.viewport_pt);
        let page_context_menu_el: Option<AnyElement> = tab_snap.as_ref().and_then(|t| {
            let menu = t.context_menu.as_ref()?;
            if self.direct_game_input {
                self.host.run_context_menu_action(self.tab_id, menu.id, None);
                return None;
            }
            Some(self.render_page_context_menu(
                menu,
                t.can_go_back,
                t.can_go_forward,
                &t.url,
                last_bounds,
                dev_for_ctx.as_ref(),
                tab_viewport_pt,
                is_zh,
                cx,
            ))
        });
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
                .w_full()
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
                .on_mouse_up(MouseButton::Left, |_, _, cx| {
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

        let mut top_bars: Vec<AnyElement> = Vec::new();
        if let Some(bar) = dialog_bar_el {
            top_bars.push(bar);
        }
        if !show_crash_overlay {
            if let Some(ref tab) = tab_snap {
                if let Some(ref pk_info) = tab.passkey_refused {
                    top_bars.push(self.render_passkey_refused_bar(pk_info, is_zh, cx));
                }
                if let Some((popup_url, count, _armed)) = tab.prompts.popup.blocked() {
                    top_bars.push(self.render_blocked_popup_bar(popup_url, count, is_zh, cx));
                }
                if let Some(pending) = tab.pending_download_saves.first() {
                    top_bars.push(self.render_exec_download_bar(pending, is_zh));
                }
                if let Some(ref video_info) = tab.unsupported_video {
                    top_bars.push(self.render_unsupported_video_bar(
                        video_info,
                        &tab.url,
                        is_zh,
                        cx,
                    ));
                }
                if let Some(dl) = tab.downloads.last() {
                    let dismissed = self
                        .dismissed_download_banner
                        .as_ref()
                        .is_some_and(|(id, st)| id == &dl.id && *st == dl.state);
                    if !dismissed {
                        top_bars.push(self.render_download_status_bar(dl, is_zh, cx));
                    }
                }
            }
        }
        let top_overlays_el: Option<AnyElement> = (!top_bars.is_empty()).then(|| {
            div()
                .id("browser-cef-top-overlays")
                .absolute()
                .top(px(8.0))
                .left(px(10.0))
                .right(px(10.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .children(top_bars)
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
                this.last_pointer_down_pos = Some(ev.position);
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
                let (dx, dy) = match ev.delta {
                    ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
                    ScrollDelta::Lines(l) => (l.x * 40.0, l.y * 40.0),
                };
                // Swipe Feed Browse mode: let vertical wheel events bubble directly to
                // `ScenesWorkspace::render`'s `SwipeWheelController` with 0 IPC hops.
                if this.swipe_browse_passthrough
                    && !ev.modifiers.control
                    && !ev.modifiers.platform
                    && dy.abs() >= dx.abs() * 0.75
                {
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
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if !this.interactive_enabled {
                    return;
                }
                this.last_user_input_at = Instant::now();
                let key = ev.keystroke.key.as_str();
                let m = ev.keystroke.modifiers;
                match classify_cef_shortcut_for_mode(
                    key,
                    m,
                    ev.keystroke.key_char.as_deref(),
                    cfg!(target_os = "macos"),
                    this.direct_game_input,
                ) {
                    CefShortcutAction::Reload { hard } => {
                        cx.emit(CefEngineSurfaceEvent::ReloadRequested { hard });
                        cx.stop_propagation();
                    }
                    CefShortcutAction::Copy => {
                        this.host.copy_selection(this.tab_id, false);
                        cx.stop_propagation();
                    }
                    CefShortcutAction::Cut => {
                        this.host.copy_selection(this.tab_id, true);
                        cx.stop_propagation();
                    }
                    CefShortcutAction::Paste { plain } => {
                        if let Some(clip) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            this.host.paste_text(this.tab_id, clip);
                        } else {
                            this.host
                                .edit_cmd(this.tab_id, if plain { "paste_plain" } else { "paste" });
                        }
                        cx.stop_propagation();
                    }
                    CefShortcutAction::SelectAll => {
                        this.host.edit_cmd(this.tab_id, "select_all");
                        cx.stop_propagation();
                    }
                    CefShortcutAction::Undo => {
                        this.host.edit_cmd(this.tab_id, "undo");
                        cx.stop_propagation();
                    }
                    CefShortcutAction::Redo => {
                        this.host.edit_cmd(this.tab_id, "redo");
                        cx.stop_propagation();
                    }
                    CefShortcutAction::BrowserChromePassthrough => {
                        // Let standalone BrowserWorkspace handle browser chrome shortcuts
                        // (Cmd+T/W/L/[/]/1..9, Ctrl+Tab) and ScenesWorkspace handle feed-switch
                        // shortcuts (PageUp/PageDown, Cmd/Ctrl+Up/Down); AppShell absorbs them in
                        // Chats side-panel mode without ever jumping focus to the chat composer.
                    }
                    CefShortcutAction::DeferToIme => {
                        // Leave plain printable keys unstopped so GPUI's EntityInputHandler
                        // handles both native CJK IME composition and single-char ASCII input.
                        this.last_plain_key_mods = gpui_modifiers_to_cef_bits(m);
                    }
                    CefShortcutAction::ForwardWebKey => {
                        let mods = gpui_modifiers_to_cef_bits(m);
                        let named = gpui_key_to_named(key).map(str::to_string);
                        let text = if named.is_some() {
                            if key.eq_ignore_ascii_case("space") {
                                Some(" ".to_string())
                            } else {
                                None
                            }
                        } else if m.platform || m.control {
                            None
                        } else {
                            ev.keystroke.key_char.clone().or_else(|| {
                                let mut chars = key.chars();
                                match (chars.next(), chars.next()) {
                                    (Some(ch), None) if ch.is_ascii_graphic() => {
                                        Some(ch.to_string())
                                    }
                                    _ => None,
                                }
                            })
                        };
                        let fallback_named = if named.is_none() && text.is_none() {
                            Some(key.to_string())
                        } else {
                            named
                        };
                        this.last_ime_commit_at = None;
                        this.host
                            .send_key(this.tab_id, true, text, fallback_named, mods);
                        cx.stop_propagation();
                    }
                }
            }))
            .on_key_up(cx.listener(|this, ev: &KeyUpEvent, _, cx| {
                if !this.interactive_enabled {
                    return;
                }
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
                let key = ev.keystroke.key.as_str();
                let mods = gpui_modifiers_to_cef_bits(m);
                let named = gpui_key_to_named(key)
                    .map(str::to_string)
                    .or_else(|| Some(key.to_string()));
                this.host.send_key(this.tab_id, false, None, named, mods);
                cx.stop_propagation();
            }))
            .child(page_content)
            .child(
                canvas(
                    |bounds, _, _| bounds,
                    move |bounds, _, window, cx| {
                        if interactive_for_ime {
                            window.handle_input(
                                &ime_focus_handle,
                                CefSurfaceInputHandler::new(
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
                .inset_0(),
            )
            .when_some(top_overlays_el, |root, bar| root.child(bar))
            .when_some(crash_overlay_el, |root, overlay| root.child(overlay))
            .when_some(stalled_pill_el, |root, pill| root.child(pill))
            .when_some(page_context_menu_el, |root, menu| root.child(menu))
            .into_any_element()
    }
}

#[cfg(test)]
mod download_ui_helper_tests {
    use super::{
        format_download_bytes, format_download_dir_display, format_download_error_text,
    };
    use std::path::Path;

    #[std::prelude::v1::test]
    fn test_format_download_bytes_scales() {
        assert_eq!(format_download_bytes(0), "0 B");
        assert_eq!(format_download_bytes(512), "512 B");
        assert_eq!(format_download_bytes(2048), "2.0 KB");
        assert_eq!(format_download_bytes(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(format_download_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
    }

    #[std::prelude::v1::test]
    fn test_format_download_dir_display_and_errors() {
        let fallback = Path::new("/tmp/custom-downloads");
        assert_eq!(
            format_download_dir_display("/tmp/custom-downloads/clip.mp4", fallback),
            "custom-downloads"
        );
        assert_eq!(
            format_download_dir_display("", fallback),
            "custom-downloads"
        );
        if let Some(home) =
            crate::views::app_shell::local_subscription_bridge::resolve_local_home_dir()
        {
            let in_home = home.join("Downloads").join("video.mp4");
            let rendered = format_download_dir_display(&in_home.to_string_lossy(), fallback);
            assert!(
                rendered == "~/Downloads" || rendered == "~\\Downloads",
                "expected ~/Downloads, got {rendered}"
            );
        }

        assert_eq!(format_download_error_text(Some("too_large"), true), "文件超出大小限制");
        assert_eq!(
            format_download_error_text(Some("too_large"), false),
            "File exceeds size limit"
        );
        assert_eq!(format_download_error_text(Some("canceled"), true), "已取消下载");
        assert_eq!(
            format_download_error_text(Some("network_failed"), false),
            "network_failed"
        );
        assert_eq!(format_download_error_text(None, true), "下载失败");
    }

    #[std::prelude::v1::test]
    fn test_bgra_frame_into_render_image_and_cached_key() {
        use super::{
            bgra_frame_into_render_image, bgra_frame_to_render_image, CachedFrameKey,
        };
        use bot_browser::engine::{BgraFrame, TabSurfaceFrame};
        use std::sync::Arc;
        use std::time::Instant;

        let sf = Arc::new(TabSurfaceFrame::new());
        let sole = BgraFrame {
            frame_id: 7,
            width: 4,
            height: 3,
            bgra: Arc::new(vec![0x55u8; 4 * 3 * 4]),
            #[cfg(target_os = "macos")]
            io_surface: None,
            captured_at: Instant::now(),
        };
        let key = CachedFrameKey::from_surface_frame(&sf, &sole);
        assert!(key.matches_frame(&sf, &sole));

        let shared_clone = sole.clone();
        assert!(key.matches_frame(&sf, &shared_clone));

        // Shared path (strong_count == 2) clones cleanly and leaves original Arc intact.
        let (_img_shared, dims_shared) =
            bgra_frame_into_render_image(shared_clone).expect("shared frame converts");
        assert_eq!(dims_shared, (4, 3));
        assert_eq!(Arc::strong_count(&sole.bgra), 1);

        // Borrowed API stays compatible.
        let (_img_ref, dims_ref) =
            bgra_frame_to_render_image(&sole).expect("borrowed frame converts");
        assert_eq!(dims_ref, (4, 3));

        // Uniquely owned path consumes Arc<Vec<u8>> via Arc::try_unwrap (weak count drops to 0 strong).
        let (_img_owned, dims_owned) =
            bgra_frame_into_render_image(sole).expect("sole-owner frame converts zero-copy");
        assert_eq!(dims_owned, (4, 3));
        assert_eq!(key.bgra_weak.strong_count(), 0);

        // A freshly allocated frame with the same id/dims must NOT match the dropped key (ABA-safe).
        let fresh = BgraFrame {
            frame_id: 7,
            width: 4,
            height: 3,
            bgra: Arc::new(vec![0x55u8; 4 * 3 * 4]),
            #[cfg(target_os = "macos")]
            io_surface: None,
            captured_at: Instant::now(),
        };
        assert!(!key.matches_frame(&sf, &fresh));

        // Validation rejects zero dims and mismatched byte lengths.
        let bad_dims = BgraFrame {
            frame_id: 8,
            width: 0,
            height: 4,
            bgra: Arc::new(Vec::new()),
            #[cfg(target_os = "macos")]
            io_surface: None,
            captured_at: Instant::now(),
        };
        assert!(bgra_frame_into_render_image(bad_dims).is_err());

        let bad_len = BgraFrame {
            frame_id: 9,
            width: 4,
            height: 4,
            bgra: Arc::new(vec![0u8; 8]),
            #[cfg(target_os = "macos")]
            io_surface: None,
            captured_at: Instant::now(),
        };
        assert!(bgra_frame_into_render_image(bad_len).is_err());
    }

    #[std::prelude::v1::test]
    fn test_classify_cef_shortcut_isolates_webpage_shortcuts_and_routes_ime() {
        use super::{classify_cef_shortcut, is_plain_printable_browser_key, CefShortcutAction};
        use gpui::Modifiers;

        let cmd = Modifiers {
            platform: true,
            ..Default::default()
        };
        let cmd_shift = Modifiers {
            platform: true,
            shift: true,
            ..Default::default()
        };
        let ctrl = Modifiers {
            control: true,
            ..Default::default()
        };
        let alt = Modifiers {
            alt: true,
            ..Default::default()
        };
        let none = Modifiers::default();

        // Standard editing commands go directly to Blink edit_cmd / copy / paste
        assert_eq!(
            classify_cef_shortcut("a", cmd, Some("a"), true),
            CefShortcutAction::SelectAll
        );
        assert_eq!(
            classify_cef_shortcut("c", cmd, Some("c"), true),
            CefShortcutAction::Copy
        );
        assert_eq!(
            classify_cef_shortcut("x", cmd, Some("x"), true),
            CefShortcutAction::Cut
        );
        assert_eq!(
            classify_cef_shortcut("v", cmd, Some("v"), true),
            CefShortcutAction::Paste { plain: false }
        );
        assert_eq!(
            classify_cef_shortcut("v", cmd_shift, Some("V"), true),
            CefShortcutAction::Paste { plain: true }
        );
        assert_eq!(
            classify_cef_shortcut("z", cmd, Some("z"), true),
            CefShortcutAction::Undo
        );
        assert_eq!(
            classify_cef_shortcut("z", cmd_shift, Some("Z"), true),
            CefShortcutAction::Redo
        );
        assert_eq!(
            classify_cef_shortcut("y", ctrl, Some("y"), false),
            CefShortcutAction::Redo
        );
        assert_eq!(
            classify_cef_shortcut("r", cmd, Some("r"), true),
            CefShortcutAction::Reload { hard: false }
        );
        assert_eq!(
            classify_cef_shortcut("f5", none, None, false),
            CefShortcutAction::Reload { hard: false }
        );

        // Webpage shortcuts that previously leaked to AppShell Composer/Sidebar/Theme MUST be forwarded & stopped
        for key in ["backspace", "delete", "left", "right", "up", "down", "b", "k", "d", "u", "enter"] {
            assert_eq!(
                classify_cef_shortcut(key, cmd, None, true),
                CefShortcutAction::ForwardWebKey,
                "macOS Cmd+{key} must stay in webpage surface"
            );
        }
        assert_eq!(
            classify_cef_shortcut("backspace", alt, None, true),
            CefShortcutAction::ForwardWebKey
        );
        assert_eq!(
            classify_cef_shortcut("backspace", none, None, true),
            CefShortcutAction::ForwardWebKey
        );
        assert_eq!(
            classify_cef_shortcut("delete", none, None, true),
            CefShortcutAction::ForwardWebKey
        );
        assert_eq!(
            classify_cef_shortcut("enter", none, Some("\n"), true),
            CefShortcutAction::ForwardWebKey
        );

        // Browser chrome shortcuts pass through for standalone BrowserWorkspace (absorbed in Chats side panel)
        for key in ["t", "w", "l", "[", "]", "1"] {
            assert_eq!(
                classify_cef_shortcut(key, cmd, None, true),
                CefShortcutAction::BrowserChromePassthrough,
                "macOS Cmd+{key} should classify as BrowserChromePassthrough"
            );
        }

        // Plain printable keys defer to EntityInputHandler for native OS CJK IME & ASCII typing
        assert!(is_plain_printable_browser_key("a", none, Some("a")));
        assert!(is_plain_printable_browser_key("space", none, Some(" ")));
        assert!(!is_plain_printable_browser_key("backspace", none, None));
        assert!(!is_plain_printable_browser_key("enter", none, Some("\n")));
        assert!(!is_plain_printable_browser_key("a", cmd, Some("a")));
        assert_eq!(
            classify_cef_shortcut("a", none, Some("a"), true),
            CefShortcutAction::DeferToIme
        );
        assert_eq!(
            classify_cef_shortcut("space", none, Some(" "), true),
            CefShortcutAction::DeferToIme
        );

        // Direct gameplay mode bypasses IME for WASD/Space/Arrows/digits while allowing feed switch shortcuts
        for (key, ch) in [
            ("w", Some("w")),
            ("a", Some("a")),
            ("s", Some("s")),
            ("d", Some("d")),
            ("space", Some(" ")),
            ("up", None),
            ("down", None),
            ("left", None),
            ("right", None),
            ("escape", None),
            ("1", Some("1")),
        ] {
            assert_eq!(
                super::classify_cef_shortcut_for_mode(key, none, ch, true, true),
                CefShortcutAction::ForwardWebKey,
                "direct_game_input must forward {key} directly without DeferToIme"
            );
        }
        assert_eq!(
            super::classify_cef_shortcut_for_mode("pageup", none, None, true, true),
            CefShortcutAction::BrowserChromePassthrough
        );
        assert_eq!(
            super::classify_cef_shortcut_for_mode("pagedown", none, None, true, true),
            CefShortcutAction::BrowserChromePassthrough
        );
        assert_eq!(
            super::classify_cef_shortcut_for_mode("up", cmd, None, true, true),
            CefShortcutAction::BrowserChromePassthrough
        );
        assert_eq!(
            super::classify_cef_shortcut_for_mode("down", ctrl, None, false, true),
            CefShortcutAction::BrowserChromePassthrough
        );
    }

    #[std::prelude::v1::test]
    fn test_browser_ime_anchor_and_utf16_selection_clamping() {
        use super::{clamp_browser_ime_anchor, clamp_ime_utf16_selection};
        use gpui::{point, px, size, Bounds};

        let bounds = Bounds::new(point(px(600.0), px(80.0)), size(px(400.0), px(700.0)));
        // No click recorded -> deterministic safe fallback inside viewport.
        let fallback = clamp_browser_ime_anchor(None, bounds);
        assert_eq!(f32::from(fallback.origin.x), 648.0);
        assert_eq!(f32::from(fallback.origin.y), 128.0);

        // Clicking ChatGPT's bottom input box anchors the candidate bar near the clicked input.
        let bottom_click = point(px(760.0), px(720.0));
        let anchored = clamp_browser_ime_anchor(Some(bottom_click), bounds);
        assert_eq!(f32::from(anchored.origin.x), 760.0);
        assert_eq!(f32::from(anchored.origin.y), 710.0);

        // Extreme coordinates clamp safely within the viewport rect.
        let clamped_low = clamp_browser_ime_anchor(Some(point(px(0.0), px(0.0))), bounds);
        assert_eq!(f32::from(clamped_low.origin.x), 608.0);
        assert_eq!(f32::from(clamped_low.origin.y), 88.0);

        let clamped_high = clamp_browser_ime_anchor(Some(point(px(9999.0), px(9999.0))), bounds);
        assert_eq!(f32::from(clamped_high.origin.x), 976.0);
        assert_eq!(f32::from(clamped_high.origin.y), 752.0);

        // UTF-16 selection clamping preserves mid-preedit caret and bounds out-of-range values.
        assert_eq!(clamp_ime_utf16_selection(5, None), 5..5);
        assert_eq!(clamp_ime_utf16_selection(5, Some(2..2)), 2..2);
        assert_eq!(clamp_ime_utf16_selection(5, Some(1..99)), 1..5);
        assert_eq!(clamp_ime_utf16_selection(0, Some(3..6)), 0..0);
    }

    #[std::prelude::v1::test]
    fn test_cef_page_context_menu_positioning_and_helpers() {
        use super::{
            estimate_cef_context_menu_height, format_selection_search_label, is_http_or_https_url,
            project_cef_context_menu_position, CEF_PAGE_CONTEXT_MENU_WIDTH_PX,
        };
        use bot_browser::engine::{
            Device, ExtensionMenuGroup, ExtensionMenuItem, ExtensionMenuItemKind, PageContextMenu,
        };

        // 1. URL validation strictly accepts http/https without control characters.
        assert!(is_http_or_https_url("https://accounts.google.com/o/oauth2/auth"));
        assert!(is_http_or_https_url("HTTP://example.com/path"));
        assert!(!is_http_or_https_url("javascript:alert(1)"));
        assert!(!is_http_or_https_url("file:///etc/passwd"));
        assert!(!is_http_or_https_url(""));
        assert!(!is_http_or_https_url("https://example.com/\nblocked"));

        // 2. Selection search label collapses whitespace and truncates cleanly for zh and en.
        assert_eq!(
            format_selection_search_label("  hello   world \n test ", false),
            "Search web for “hello world test”"
        );
        let long_zh = format_selection_search_label("这是一段非常长的中文测试文本用于验证搜索菜单截断逻辑", true);
        assert!(long_zh.starts_with("搜索“"));
        assert!(long_zh.ends_with("…”"));

        // 3. Height estimation scales monotonically as sections (link/image/selection/extensions) appear.
        let base_menu = PageContextMenu {
            id: 1,
            x: 100,
            y: 100,
            page_url: "https://chatgpt.com/".to_string(),
            frame_url: "https://chatgpt.com/".to_string(),
            link_url: None,
            src_url: None,
            selection_text: String::new(),
            is_editable: false,
            is_image: false,
            has_image_contents: false,
            can_cut: false,
            can_copy: false,
            can_paste: false,
            can_select_all: true,
            misspelled_word: None,
            suggestions: Vec::new(),
            spellcheck: false,
            languages: Vec::new(),
            dictionaries: Vec::new(),
            extensions: Vec::new(),
        };
        let mut link_menu = base_menu.clone();
        link_menu.link_url = Some("https://accounts.google.com/o/oauth2/auth".to_string());
        let mut full_menu = link_menu.clone();
        full_menu.is_image = true;
        full_menu.src_url = Some("https://cdn.example.com/a.png".to_string());
        full_menu.selection_text = "Google 授权窗口".to_string();
        full_menu.extensions.push(ExtensionMenuGroup {
            ext_id: "ext-1".to_string(),
            title: "Translator".to_string(),
            items: vec![ExtensionMenuItem {
                id: "item-1".to_string(),
                title: "Translate".to_string(),
                kind: ExtensionMenuItemKind::Normal,
                checked: false,
                enabled: true,
                children: Vec::new(),
            }],
        });

        let h_base = estimate_cef_context_menu_height(&base_menu, "https://chatgpt.com/");
        let h_link = estimate_cef_context_menu_height(&link_menu, "https://chatgpt.com/");
        let h_full = estimate_cef_context_menu_height(&full_menu, "https://chatgpt.com/");
        assert!(h_link > h_base + 90.0, "link section must increase estimated height");
        assert!(h_full > h_link + 120.0, "image + selection + extension must increase height");

        // 4. Narrow Side Panel (380x600): right-clicking near bottom-right flips left & up inside viewport.
        let (left_sp, top_sp, max_h_sp) = project_cef_context_menu_position(
            340.0,
            540.0,
            (380.0, 600.0),
            None,
            None,
            Some((380.0, 600.0)),
            CEF_PAGE_CONTEXT_MENU_WIDTH_PX,
            h_link,
        );
        assert!(left_sp >= 8.0 && left_sp + CEF_PAGE_CONTEXT_MENU_WIDTH_PX <= 380.0 - 8.0 + 0.5);
        assert!(top_sp >= 8.0 && top_sp + h_link.min(max_h_sp) <= 600.0 - 8.0 + 0.5);
        assert!(left_sp < 340.0, "right-edge click in side panel must flip menu left");
        assert!(top_sp < 540.0, "bottom-edge click in side panel must flip menu up");

        // 5. Wide Full-View Browser (1600x900): clicking at (1100, 620) stays near cursor (no legacy 680/460 clamp!).
        let (left_wide, top_wide, _max_h_wide) = project_cef_context_menu_position(
            1100.0,
            620.0,
            (1600.0, 900.0),
            None,
            None,
            Some((1600.0, 900.0)),
            CEF_PAGE_CONTEXT_MENU_WIDTH_PX,
            h_link,
        );
        assert!(
            left_wide >= 1098.0 && left_wide <= 1110.0,
            "wide viewport menu must anchor near 1100px, got {left_wide}"
        );
        assert!(
            top_wide >= 250.0 && top_wide <= 626.0,
            "wide viewport menu must anchor near click/flipped-up position, got {top_wide}"
        );

        // 6. Short split pane (360x260) clamps max_h so overflow_y_scroll keeps menu fully reachable.
        let (left_short, top_short, max_h_short) = project_cef_context_menu_position(
            120.0,
            130.0,
            (360.0, 260.0),
            None,
            None,
            Some((360.0, 260.0)),
            CEF_PAGE_CONTEXT_MENU_WIDTH_PX,
            h_full,
        );
        assert!(left_short >= 8.0);
        assert!(top_short >= 8.0);
        assert!(max_h_short <= 260.0 - 16.0 + 0.5);

        // 7. Device emulation letterbox offset projects CEF device coords into centered frame rect.
        let dev = Device {
            width: 390,
            height: 844,
            preset: Some("iphone-18-pro".to_string()),
            profile: bot_browser::engine::Profile::Phone,
            scale: None,
        };
        let (left_dev, top_dev, _) = project_cef_context_menu_position(
            100.0,
            200.0,
            (1000.0, 900.0),
            Some(&dev),
            None,
            Some((390.0, 844.0)),
            CEF_PAGE_CONTEXT_MENU_WIDTH_PX,
            h_base,
        );
        // Centered 390x844 inside 1000x900 starts at x ≈ 305, so CEF x=100 projects near 405..410.
        assert!(
            left_dev > 390.0 && left_dev < 430.0,
            "device emulation menu must offset by letterbox x origin, got {left_dev}"
        );
        assert!(top_dev > 190.0 && top_dev < 250.0);
    }

    #[std::prelude::v1::test]
    fn test_staged_frame_replacement_recycles_buffers_to_surface_pool() {
        use super::{
            bgra_frame_into_render_image_with_surface, replace_staged_bgra_frame, CachedFrameKey,
        };
        use bot_browser::engine::TabSurfaceFrame;
        use std::sync::Arc;

        let sf = Arc::new(TabSurfaceFrame::new());
        let frame_bytes = 32 * 32 * 4;

        // 1. Frame 1 is acquired, pushed, taken, and staged in CefEngineSurface's pending slot.
        let mut buf1 = sf.acquire_buffer(frame_bytes);
        let ptr1 = buf1.as_ptr() as usize;
        buf1.resize(frame_bytes, 0x11);
        sf.push_bgra_with_decode_us(1, 32, 32, buf1, Some(150));
        let (gen1, frame1) = sf.take_latest_if_newer(0).expect("frame 1");
        let key1 = CachedFrameKey::from_surface_frame(&sf, &frame1);
        let mut staged = None;
        assert!(!replace_staged_bgra_frame(
            &mut staged,
            Some((Arc::clone(&sf), gen1, key1, frame1)),
        ));

        // 2. Frame 2 arrives BEFORE vsync paint and replaces the staged frame ->
        //    Frame 1's pixel Vec<u8> MUST be recycled back into `TabSurfaceFrame`'s buffer pool!
        let mut buf2 = sf.acquire_buffer(frame_bytes);
        buf2.resize(frame_bytes, 0x22);
        sf.push_bgra_with_decode_us(2, 32, 32, buf2, Some(120));
        let (gen2, frame2) = sf.take_latest_if_newer(gen1).expect("frame 2");
        let key2 = CachedFrameKey::from_surface_frame(&sf, &frame2);
        assert!(
            replace_staged_bgra_frame(&mut staged, Some((Arc::clone(&sf), gen2, key2, frame2))),
            "replacing an unrendered staged frame must recycle its pixel buffer to TabSurfaceFrame"
        );
        let stats_mid = sf.transport_stats();
        assert_eq!(stats_mid.buffers_recycled, 1);
        assert_eq!(stats_mid.pool_available, 1);

        // 3. Next acquire_buffer hits the recycled Frame 1 allocation at the exact same address!
        let recycled_buf = sf.acquire_buffer(frame_bytes);
        assert_eq!(
            recycled_buf.as_ptr() as usize,
            ptr1,
            "TabSurfaceFrame must hand back the exact recycled buffer from CefEngineSurface"
        );
        assert_eq!(sf.transport_stats().pool_hits, 1);
        sf.recycle_buffer(recycled_buf);

        // 4. Shared-Arc fallback in `bgra_frame_into_render_image_with_surface` draws from pool.
        let (_s_sf, _s_gen, _s_key, staged_frame2) = staged.take().expect("staged frame 2");
        let shared_clone = staged_frame2.clone();
        let hits_before = sf.transport_stats().pool_hits;
        let (_img, dims) = bgra_frame_into_render_image_with_surface(shared_clone, Some(&sf))
            .expect("shared clone converts via recycled pool buffer");
        assert_eq!(dims, (32, 32));
        assert_eq!(sf.transport_stats().pool_hits, hits_before + 1);

        // 5. Invalid frame passed to `bgra_frame_into_render_image_with_surface` still recycles!
        let bad_frame = bot_browser::engine::BgraFrame {
            frame_id: 99,
            width: 32,
            height: 32,
            bgra: Arc::new(vec![0u8; 64]),
            #[cfg(target_os = "macos")]
            io_surface: None,
            captured_at: std::time::Instant::now(),
        };
        let recycled_before = sf.transport_stats().buffers_recycled;
        assert!(bgra_frame_into_render_image_with_surface(bad_frame, Some(&sf)).is_err());
        assert_eq!(sf.transport_stats().buffers_recycled, recycled_before + 1);
        // Cleanly recycle `staged_frame2` too.
        assert!(sf.recycle_frame(staged_frame2));
    }

    #[std::prelude::v1::test]
    fn test_desired_frame_rate_and_vsync_notify_coalescing() {
        use super::{desired_cef_frame_rate_fps, should_coalesce_vsync_notify};
        use std::time::{Duration, Instant};

        // Active Swipe Feed direct_game_input requests full display-matched rate (60..=120 Hz).
        assert_eq!(desired_cef_frame_rate_fps(true, true, true, 120), 120);
        assert_eq!(desired_cef_frame_rate_fps(true, true, true, 144), 120);
        assert_eq!(desired_cef_frame_rate_fps(true, true, true, 60), 60);
        // Standard interactive browsing stays capped at 60 Hz; AI-watch & hidden throttle to 15 Hz.
        assert_eq!(desired_cef_frame_rate_fps(true, true, false, 120), 60);
        assert_eq!(desired_cef_frame_rate_fps(true, false, false, 120), 15);
        assert_eq!(desired_cef_frame_rate_fps(false, true, true, 120), 15);
        assert_eq!(desired_cef_frame_rate_fps(false, true, false, 60), 15);

        // Vsync coalescing suppresses duplicate `cx.notify()` calls while a vsync render is pending
        // and immediately re-arms once `render()` clears `pending_vsync_notify_at` (None) or
        // after the 100ms headless fallback window elapses.
        let t0 = Instant::now();
        assert!(!should_coalesce_vsync_notify(None, t0));
        assert!(should_coalesce_vsync_notify(
            Some(t0),
            t0 + Duration::from_millis(4)
        ));
        assert!(should_coalesce_vsync_notify(
            Some(t0),
            t0 + Duration::from_millis(16)
        ));
        assert!(!should_coalesce_vsync_notify(
            Some(t0),
            t0 + Duration::from_millis(105)
        ));
    }
}



