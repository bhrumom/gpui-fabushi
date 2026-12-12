//! Atomic single-frame region capture, surrounding window context cropping,
//! thumbnail generation, and bounded OS-native OCR for Fabushi Point and Chat (指向提问).
//!
//! Captures the target display ONCE and crops both the padded target selection and
//! optional surrounding window context from the exact same backing frame (zero double
//! capture overhead, zero placeholder/fake screenshots).

use crate::ax_platform::point_inspect::{MAX_AX_TEXT_BYTES, sanitize_snippet, truncate_utf8_bytes};
use crate::capture::{CaptureFormat, CapturedFrame, ScreenCaptureEngine};
use crate::error::RemoteEngineError;
use crate::grounding::{OcrProvider, OcrTextSpan, OsNativeOcrProvider};
use crate::input::effective_logical_dimensions;
use gpui_telegram_proto::remote_control_contracts::DisplayInfoDto;
use image::{DynamicImage, ImageFormat, RgbaImage};
use std::io::Cursor;

/// Default maximum long edge (px) for the primary target vision attachment.
const DEFAULT_MAX_LONG_EDGE_PX: u32 = 1568;
/// Default maximum long edge (px) for the secondary surrounding window context image.
const DEFAULT_MAX_CONTEXT_LONG_EDGE_PX: u32 = 1024;
/// Maximum thumbnail dimensions (`160×120` preserving aspect ratio) for GPUI preview chips.
const THUMB_MAX_WIDTH: u32 = 160;
const THUMB_MAX_HEIGHT: u32 = 120;
/// Surrounding window context PNG is skipped if it exceeds 1.5 MiB.
const MAX_CONTEXT_PNG_BYTES: usize = 1_536 * 1024;
/// Surrounding context is captured only when selection covers strictly less than 45% of window area.
const SURROUNDING_CONTEXT_COVERAGE_THRESHOLD: f64 = 0.45;
/// Maximum native display capture width requested from ScreenCaptureKit before cropping.
const MAX_NATIVE_DISPLAY_CAPTURE_WIDTH: u32 = 6144;
/// Maximum long edge passed into OS Vision OCR so recognition stays well within its 2.5s budget.
const MAX_OCR_LONG_EDGE_PX: u32 = 2560;

/// Parameters controlling an atomic Point and Chat region + context capture.
#[derive(Debug, Clone, PartialEq)]
pub struct PointCaptureRequest {
    pub display_index: usize,
    /// Target selection `[x, y, w, h]` in logical screen coordinates.
    pub selection_logical: [f32; 4],
    /// Optional enclosing window `[x, y, w, h]` in logical screen coordinates.
    pub window_logical: Option<[f32; 4]>,
    /// Extra logical pixel padding added around `selection_logical` (clamped to display bounds).
    pub pad_logical_px: f32,
    /// Maximum long edge in pixels for `target_png` (e.g. `1568`).
    pub max_long_edge_px: u32,
    /// Maximum long edge in pixels for `context_png` (e.g. `1024`).
    pub max_context_long_edge_px: u32,
    /// Whether to crop the enclosing window from the same frame when selection covers `< 45%`.
    pub include_surrounding_context: bool,
    /// Whether to invoke OS-native OCR (`OsNativeOcrProvider`) on the cropped target image.
    pub run_ocr: bool,
}

/// Output bundle returned by [`capture_point_and_chat_bundle`].
#[derive(Debug, Clone, PartialEq)]
pub struct PointCaptureBundle {
    pub target_png: Vec<u8>,
    pub target_width: u32,
    pub target_height: u32,
    /// Compact RGBA8 preview buffer (max `160×120`, aspect-preserving) for GPUI thumbnails.
    pub thumb_rgba: Vec<u8>,
    pub thumb_width: u32,
    pub thumb_height: u32,
    pub context_png: Option<Vec<u8>>,
    pub context_width: u32,
    pub context_height: u32,
    pub ocr_text: String,
    pub scale_factor: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PhysicalCropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Captures the target display once and builds the full Point and Chat multimodal bundle:
/// crisp cropped target PNG, compact RGBA8 thumbnail (`<= 160×120`), optional surrounding
/// window context PNG (`<= 1.5 MiB`), and bounded OS-native OCR text.
///
/// Never fabricates placeholder screenshots: if OS capture or permission fails, returns `Err(...)`.
pub fn capture_point_and_chat_bundle(
    req: &PointCaptureRequest,
) -> Result<PointCaptureBundle, String> {
    validate_logical_rect(req.selection_logical, "selection_logical")?;

    let engine = ScreenCaptureEngine::new();
    let displays = engine
        .list_displays()
        .map_err(|err| format!("failed to enumerate active displays: {err}"))?;
    if displays.is_empty() {
        return Err("no active displays found for screen capture".to_string());
    }

    let display_info =
        select_display_for_point_capture(&displays, req.display_index, req.selection_logical)?
            .clone();

    let frame_rgba = capture_display_rgba_atomic(&engine, &display_info)?;
    build_bundle_from_rgba(&frame_rgba, &display_info, req, None)
}

fn display_contains_selection_center(display: &DisplayInfoDto, selection_logical: [f32; 4]) -> bool {
    let (lw, lh) = effective_logical_dimensions(display);
    let disp_size_logical = (f64::from(lw.max(1)), f64::from(lh.max(1)));
    let fallback_scale = f64::from(display.scale_factor_x100.max(100)) / 100.0;
    let scale_x = if display.width > 0 {
        f64::from(display.width) / disp_size_logical.0
    } else {
        fallback_scale
    };
    let scale_y = if display.height > 0 {
        f64::from(display.height) / disp_size_logical.1
    } else {
        fallback_scale
    };
    let origin = resolve_display_logical_origin(
        display,
        selection_logical,
        disp_size_logical,
        scale_x,
        scale_y,
    );
    let cx = f64::from(selection_logical[0]) + f64::from(selection_logical[2]) * 0.5;
    let cy = f64::from(selection_logical[1]) + f64::from(selection_logical[3]) * 0.5;
    cx >= origin.0
        && cy >= origin.1
        && cx < origin.0 + disp_size_logical.0
        && cy < origin.1 + disp_size_logical.1
}

/// Resolves the target display for Point and Chat capture, falling back to the display whose
/// logical bounds contain `selection_logical`'s center whenever multi-monitor display indexing
/// differs between the UI layer and `ScreenCaptureEngine::list_displays()`.
pub(crate) fn select_display_for_point_capture<'a>(
    displays: &'a [DisplayInfoDto],
    requested_index: usize,
    selection_logical: [f32; 4],
) -> Result<&'a DisplayInfoDto, String> {
    if displays.is_empty() {
        return Err("no active displays found for screen capture".to_string());
    }
    let requested_u32 = u32::try_from(requested_index).unwrap_or(u32::MAX);
    let by_index = displays
        .iter()
        .find(|d| d.display_id == requested_u32)
        .or_else(|| displays.get(requested_index));

    if let Some(cand) = by_index {
        if displays.len() <= 1 || display_contains_selection_center(cand, selection_logical) {
            return Ok(cand);
        }
        if let Some(by_center) = displays
            .iter()
            .find(|d| display_contains_selection_center(d, selection_logical))
        {
            return Ok(by_center);
        }
        return Ok(cand);
    }

    if let Some(by_center) = displays
        .iter()
        .find(|d| display_contains_selection_center(d, selection_logical))
    {
        return Ok(by_center);
    }

    Err(format!(
        "display index {requested_index} not found ({} active display(s))",
        displays.len()
    ))
}

fn capture_display_rgba_atomic(
    engine: &ScreenCaptureEngine,
    display: &DisplayInfoDto,
) -> Result<RgbaImage, String> {
    let display_id = display.display_id;
    let backend = engine.backend_ref();

    // Fast RGBA path (Windows/Linux xcap and custom RGBA backends).
    if let Some(rgba) = backend
        .capture_rgba(display_id)
        .map_err(|err| format_capture_error(display_id, err))?
    {
        if rgba.width() == 0 || rgba.height() == 0 {
            return Err(format!("captured display {display_id} frame was empty (0x0)"));
        }
        return Ok(rgba);
    }

    // Native macOS ScreenCaptureKit path: request native Retina resolution in BGRA8 without cursor
    // so we avoid an intermediate PNG encode/decode pass and capture crisp text.
    let native_width = display
        .width
        .clamp(2560, MAX_NATIVE_DISPLAY_CAPTURE_WIDTH);
    match backend.capture_display_scaled(
        display_id,
        CaptureFormat::Bgra8,
        Some(native_width),
        None,
        false,
    ) {
        Ok(frame) => captured_frame_to_rgba(frame),
        Err(err @ RemoteEngineError::PermissionDenied(_)) => {
            Err(format_capture_error(display_id, err))
        }
        Err(primary_err) => {
            // Fall back to standard PNG capture on legacy macOS backends if BGRA8 failed.
            let fallback_frame = engine
                .capture_screen(display_id, CaptureFormat::Png)
                .map_err(|fallback_err| {
                    format!(
                        "{}; PNG fallback failed: {fallback_err}",
                        format_capture_error(display_id, primary_err)
                    )
                })?;
            captured_frame_to_rgba(fallback_frame)
        }
    }
}

fn format_capture_error(display_id: u32, err: RemoteEngineError) -> String {
    match err {
        RemoteEngineError::PermissionDenied(msg) => {
            format!("Screen Recording permission denied: {msg}")
        }
        other => format!("screen capture failed on display {display_id}: {other}"),
    }
}

fn captured_frame_to_rgba(frame: CapturedFrame) -> Result<RgbaImage, String> {
    if frame.width == 0 || frame.height == 0 {
        return Err("captured display frame has zero dimensions".to_string());
    }
    let expected_raw_len = (frame.width as usize)
        .checked_mul(frame.height as usize)
        .and_then(|px| px.checked_mul(4));
    if frame.mime_type == "application/octet-stream" && Some(frame.data.len()) == expected_raw_len {
        let mut rgba = frame.data;
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
            px[3] = 255;
        }
        return RgbaImage::from_raw(frame.width, frame.height, rgba)
            .ok_or_else(|| "failed to construct RGBA image from raw BGRA8 frame".to_string());
    }
    image::load_from_memory(&frame.data)
        .map(|img| img.to_rgba8())
        .map_err(|err| format!("failed to decode captured display frame: {err}"))
}

pub(crate) fn build_bundle_from_rgba(
    frame_rgba: &RgbaImage,
    display_info: &DisplayInfoDto,
    req: &PointCaptureRequest,
    ocr_override: Option<String>,
) -> Result<PointCaptureBundle, String> {
    validate_logical_rect(req.selection_logical, "selection_logical")?;

    let frame_w = frame_rgba.width();
    let frame_h = frame_rgba.height();
    if frame_w == 0 || frame_h == 0 {
        return Err("captured display frame is empty (0x0)".to_string());
    }

    let (logical_w, logical_h) = effective_logical_dimensions(display_info);
    let disp_size_logical = (f64::from(logical_w.max(1)), f64::from(logical_h.max(1)));
    let scale_x = f64::from(frame_w) / disp_size_logical.0;
    let scale_y = f64::from(frame_h) / disp_size_logical.1;
    let disp_origin_logical = resolve_display_logical_origin(
        display_info,
        req.selection_logical,
        disp_size_logical,
        scale_x,
        scale_y,
    );

    let target_crop = compute_physical_crop_rect(
        req.selection_logical,
        req.pad_logical_px,
        disp_origin_logical,
        disp_size_logical,
        frame_w,
        frame_h,
    )?;

    let cropped_target = image::imageops::crop_imm(
        frame_rgba,
        target_crop.x,
        target_crop.y,
        target_crop.width,
        target_crop.height,
    )
    .to_image();

    let ocr_text = if req.run_ocr {
        if let Some(override_text) = ocr_override {
            format_ocr_text(&override_text)
        } else {
            run_bounded_native_ocr(&cropped_target)
        }
    } else {
        String::new()
    };

    let max_long_edge = if req.max_long_edge_px == 0 {
        DEFAULT_MAX_LONG_EDGE_PX
    } else {
        req.max_long_edge_px
    };
    let target_img = downscale_to_long_edge(&cropped_target, max_long_edge);
    let target_width = target_img.width();
    let target_height = target_img.height();
    let target_png = encode_png_rgba(&target_img)?;

    let (thumb_w, thumb_h) =
        compute_thumbnail_dimensions(target_width, target_height, THUMB_MAX_WIDTH, THUMB_MAX_HEIGHT);
    let thumb_img = if thumb_w == target_width && thumb_h == target_height {
        target_img
    } else {
        image::imageops::resize(
            &target_img,
            thumb_w,
            thumb_h,
            image::imageops::FilterType::Triangle,
        )
    };
    let thumb_width = thumb_img.width();
    let thumb_height = thumb_img.height();
    let thumb_rgba = thumb_img.into_raw();

    let (context_png, context_width, context_height) = if req.include_surrounding_context {
        maybe_crop_surrounding_context(
            frame_rgba,
            req.selection_logical,
            req.window_logical,
            disp_origin_logical,
            disp_size_logical,
            req.max_context_long_edge_px,
        )
    } else {
        (None, 0, 0)
    };

    let scale_factor = (((scale_x + scale_y) * 0.5) as f32).max(0.1);

    Ok(PointCaptureBundle {
        target_png,
        target_width,
        target_height,
        thumb_rgba,
        thumb_width,
        thumb_height,
        context_png,
        context_width,
        context_height,
        ocr_text,
        scale_factor,
    })
}

fn maybe_crop_surrounding_context(
    frame_rgba: &RgbaImage,
    selection_logical: [f32; 4],
    window_logical: Option<[f32; 4]>,
    disp_origin_logical: (f64, f64),
    disp_size_logical: (f64, f64),
    max_context_long_edge_px: u32,
) -> (Option<Vec<u8>>, u32, u32) {
    let Some(win_rect) = window_logical else {
        return (None, 0, 0);
    };
    if !should_capture_surrounding_context(selection_logical, win_rect) {
        return (None, 0, 0);
    }
    let Ok(win_crop) = compute_physical_crop_rect(
        win_rect,
        0.0,
        disp_origin_logical,
        disp_size_logical,
        frame_rgba.width(),
        frame_rgba.height(),
    ) else {
        return (None, 0, 0);
    };

    let cropped_win = image::imageops::crop_imm(
        frame_rgba,
        win_crop.x,
        win_crop.y,
        win_crop.width,
        win_crop.height,
    )
    .to_image();
    let max_ctx_edge = if max_context_long_edge_px == 0 {
        DEFAULT_MAX_CONTEXT_LONG_EDGE_PX
    } else {
        max_context_long_edge_px
    };
    let scaled_win = downscale_to_long_edge(&cropped_win, max_ctx_edge);
    let ctx_w = scaled_win.width();
    let ctx_h = scaled_win.height();
    match encode_png_rgba(&scaled_win) {
        Ok(png) if png.len() <= MAX_CONTEXT_PNG_BYTES => (Some(png), ctx_w, ctx_h),
        _ => (None, 0, 0),
    }
}

fn run_bounded_native_ocr(cropped: &RgbaImage) -> String {
    let ocr_input = downscale_to_long_edge(cropped, MAX_OCR_LONG_EDGE_PX);
    let provider = OsNativeOcrProvider;
    match provider.recognize_rgba(&ocr_input) {
        Ok(spans) => join_ocr_spans(&spans),
        Err(_) => String::new(),
    }
}

pub(crate) fn join_ocr_spans(spans: &[OcrTextSpan]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for span in spans {
        let cleaned = sanitize_snippet(&span.text, MAX_AX_TEXT_BYTES);
        if !cleaned.is_empty() {
            lines.push(cleaned);
        }
    }
    truncate_utf8_bytes(&lines.join("\n"), MAX_AX_TEXT_BYTES)
}

fn format_ocr_text(raw: &str) -> String {
    let lines: Vec<String> = raw
        .lines()
        .map(|l| sanitize_snippet(l, MAX_AX_TEXT_BYTES))
        .filter(|l| !l.is_empty())
        .collect();
    truncate_utf8_bytes(&lines.join("\n"), MAX_AX_TEXT_BYTES)
}

fn validate_logical_rect(rect: [f32; 4], name: &str) -> Result<(), String> {
    let [x, y, w, h] = rect;
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
        return Err(format!("{name} contains non-finite coordinates"));
    }
    if w <= 0.5 || h <= 0.5 {
        return Err(format!(
            "{name} must have positive dimensions (got {w}x{h})"
        ));
    }
    Ok(())
}

/// Resolves the logical origin of `display`, handling Windows secondary HiDPI displays where
/// `xcap` reports physical `rcMonitor.left/top` while GPUI reports logical `rcMonitor / scale`.
pub(crate) fn resolve_display_logical_origin(
    display: &DisplayInfoDto,
    selection_logical: [f32; 4],
    disp_size_logical: (f64, f64),
    scale_x: f64,
    scale_y: f64,
) -> (f64, f64) {
    let raw_origin = (f64::from(display.origin_x), f64::from(display.origin_y));
    if !cfg!(target_os = "windows")
        || (display.origin_x == 0 && display.origin_y == 0)
        || (scale_x <= 1.01 && scale_y <= 1.01)
    {
        return raw_origin;
    }
    let scaled_origin = (
        f64::from(display.origin_x) / scale_x.max(1.0),
        f64::from(display.origin_y) / scale_y.max(1.0),
    );
    let intersects = |origin: (f64, f64)| -> bool {
        let sx0 = f64::from(selection_logical[0]);
        let sy0 = f64::from(selection_logical[1]);
        let sx1 = sx0 + f64::from(selection_logical[2]);
        let sy1 = sy0 + f64::from(selection_logical[3]);
        sx1 > origin.0
            && sy1 > origin.1
            && sx0 < origin.0 + disp_size_logical.0
            && sy0 < origin.1 + disp_size_logical.1
    };
    if !intersects(raw_origin) && intersects(scaled_origin) {
        scaled_origin
    } else {
        raw_origin
    }
}

/// Computes the exact physical pixel crop rectangle for `rect_logical` padded by `pad_logical_px`
/// and clamped cleanly inside `[0, frame_width] × [0, frame_height]`.
pub(crate) fn compute_physical_crop_rect(
    rect_logical: [f32; 4],
    pad_logical_px: f32,
    display_origin_logical: (f64, f64),
    display_size_logical: (f64, f64),
    frame_width: u32,
    frame_height: u32,
) -> Result<PhysicalCropRect, String> {
    validate_logical_rect(rect_logical, "crop rect")?;
    if frame_width == 0 || frame_height == 0 {
        return Err("target frame dimensions must be positive".to_string());
    }
    if display_size_logical.0 <= 0.0 || display_size_logical.1 <= 0.0 {
        return Err("display logical dimensions must be positive".to_string());
    }

    let pad = if pad_logical_px.is_finite() {
        f64::from(pad_logical_px.max(0.0))
    } else {
        0.0
    };
    let (ox, oy) = display_origin_logical;
    let (lw, lh) = display_size_logical;
    let disp_x1 = ox + lw;
    let disp_y1 = oy + lh;

    let [rx, ry, rw, rh] = rect_logical;
    let lx0 = (f64::from(rx) - pad).clamp(ox, disp_x1);
    let ly0 = (f64::from(ry) - pad).clamp(oy, disp_y1);
    let lx1 = (f64::from(rx) + f64::from(rw) + pad).clamp(ox, disp_x1);
    let ly1 = (f64::from(ry) + f64::from(rh) + pad).clamp(oy, disp_y1);

    if lx1 <= lx0 || ly1 <= ly0 {
        return Err(format!(
            "selection rect [{rx}, {ry}, {rw}, {rh}] does not intersect display bounds [{ox}, {oy}, {lw}, {lh}]"
        ));
    }

    let scale_x = f64::from(frame_width) / lw;
    let scale_y = f64::from(frame_height) / lh;

    let px0 = ((lx0 - ox) * scale_x)
        .floor()
        .clamp(0.0, f64::from(frame_width.saturating_sub(1))) as u32;
    let py0 = ((ly0 - oy) * scale_y)
        .floor()
        .clamp(0.0, f64::from(frame_height.saturating_sub(1))) as u32;
    let px1 = ((lx1 - ox) * scale_x)
        .ceil()
        .clamp(f64::from(px0.saturating_add(1)), f64::from(frame_width)) as u32;
    let py1 = ((ly1 - oy) * scale_y)
        .ceil()
        .clamp(f64::from(py0.saturating_add(1)), f64::from(frame_height)) as u32;

    Ok(PhysicalCropRect {
        x: px0,
        y: py0,
        width: px1.saturating_sub(px0).max(1),
        height: py1.saturating_sub(py0).max(1),
    })
}

/// Returns `true` when `selection` covers strictly less than 45% of `window`'s area.
pub(crate) fn should_capture_surrounding_context(selection: [f32; 4], window: [f32; 4]) -> bool {
    let [_, _, sw, sh] = selection;
    let [_, _, ww, wh] = window;
    if !sw.is_finite()
        || !sh.is_finite()
        || !ww.is_finite()
        || !wh.is_finite()
        || sw <= 0.5
        || sh <= 0.5
        || ww <= 1.0
        || wh <= 1.0
    {
        return false;
    }
    let sel_area = f64::from(sw) * f64::from(sh);
    let win_area = f64::from(ww) * f64::from(wh);
    sel_area < win_area * SURROUNDING_CONTEXT_COVERAGE_THRESHOLD
}

/// Computes aspect-preserving dimensions bounded by `max_long_edge` without upscaling.
pub(crate) fn compute_long_edge_dimensions(
    width: u32,
    height: u32,
    max_long_edge: u32,
) -> (u32, u32) {
    let w = width.max(1);
    let h = height.max(1);
    let long_edge = w.max(h);
    if max_long_edge == 0 || long_edge <= max_long_edge {
        return (w, h);
    }
    let scale = f64::from(max_long_edge) / f64::from(long_edge);
    let dst_w = (f64::from(w) * scale)
        .round()
        .clamp(1.0, f64::from(max_long_edge)) as u32;
    let dst_h = (f64::from(h) * scale)
        .round()
        .clamp(1.0, f64::from(max_long_edge)) as u32;
    (dst_w, dst_h)
}

/// Computes aspect-preserving thumbnail dimensions fitting within `(max_w, max_h)` without upscaling.
pub(crate) fn compute_thumbnail_dimensions(
    width: u32,
    height: u32,
    max_w: u32,
    max_h: u32,
) -> (u32, u32) {
    let w = width.max(1);
    let h = height.max(1);
    let mw = max_w.max(1);
    let mh = max_h.max(1);
    if w <= mw && h <= mh {
        return (w, h);
    }
    let scale = (f64::from(mw) / f64::from(w)).min(f64::from(mh) / f64::from(h));
    let dst_w = (f64::from(w) * scale).round().clamp(1.0, f64::from(mw)) as u32;
    let dst_h = (f64::from(h) * scale).round().clamp(1.0, f64::from(mh)) as u32;
    (dst_w, dst_h)
}

fn downscale_to_long_edge(img: &RgbaImage, max_long_edge: u32) -> RgbaImage {
    let (dst_w, dst_h) = compute_long_edge_dimensions(img.width(), img.height(), max_long_edge);
    if dst_w == img.width() && dst_h == img.height() {
        img.clone()
    } else {
        image::imageops::resize(img, dst_w, dst_h, image::imageops::FilterType::Triangle)
    }
}

fn encode_png_rgba(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img.clone())
        .write_to(&mut out, ImageFormat::Png)
        .map_err(|err| format!("PNG encode failed: {err}"))?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn sample_display_2x() -> DisplayInfoDto {
        DisplayInfoDto {
            display_id: 0,
            name: "Retina".to_string(),
            width: 2880,
            height: 1800,
            scale_factor_x100: 200,
            is_primary: true,
            is_virtual: false,
            refresh_hz: 60,
            origin_x: 0,
            origin_y: 0,
            logical_width: 1440,
            logical_height: 900,
            native_display_id: 1,
        }
    }

    #[test]
    fn physical_crop_rect_handles_hidpi_padding_and_clamping() {
        // 2x Retina display: logical [100, 50, 200, 100] with 12px pad -> logical [88, 38, 224, 124]
        // -> physical [176, 76, 448, 248].
        let crop = compute_physical_crop_rect(
            [100.0, 50.0, 200.0, 100.0],
            12.0,
            (0.0, 0.0),
            (1440.0, 900.0),
            2880,
            1800,
        )
        .expect("crop should succeed");
        assert_eq!(
            crop,
            PhysicalCropRect {
                x: 176,
                y: 76,
                width: 448,
                height: 248,
            }
        );

        // Edge clamping near top-left and bottom-right on a secondary display at origin (1440, -100).
        let clamped = compute_physical_crop_rect(
            [1442.0, -98.0, 50.0, 40.0],
            20.0,
            (1440.0, -100.0),
            (1920.0, 1080.0),
            2880,
            1620,
        )
        .expect("clamped crop should succeed");
        assert_eq!(clamped.x, 0);
        assert_eq!(clamped.y, 0);
        assert!(clamped.width > 0 && clamped.x + clamped.width <= 2880);
        assert!(clamped.height > 0 && clamped.y + clamped.height <= 1620);

        // Completely outside display bounds must fail cleanly.
        assert!(
            compute_physical_crop_rect(
                [3000.0, 2000.0, 100.0, 100.0],
                0.0,
                (0.0, 0.0),
                (1440.0, 900.0),
                2880,
                1800,
            )
            .is_err()
        );
    }

    #[test]
    fn thumbnail_and_long_edge_sizing_preserve_aspect_without_upscaling() {
        // Wide landscape -> limited by width 160.
        assert_eq!(compute_thumbnail_dimensions(1600, 400, 160, 120), (160, 40));
        // Tall portrait -> limited by height 120.
        assert_eq!(compute_thumbnail_dimensions(300, 900, 160, 120), (40, 120));
        // Already smaller -> unchanged (never upscaled).
        assert_eq!(compute_thumbnail_dimensions(80, 60, 160, 120), (80, 60));

        // Long edge cap 1568px.
        assert_eq!(compute_long_edge_dimensions(3136, 1568, 1568), (1568, 784));
        assert_eq!(compute_long_edge_dimensions(800, 600, 1568), (800, 600));
    }

    #[test]
    fn surrounding_context_threshold_requires_strictly_under_45_percent() {
        let win = [0.0, 0.0, 1000.0, 1000.0];
        assert!(should_capture_surrounding_context(
            [100.0, 100.0, 600.0, 700.0], // 42%
            win
        ));
        assert!(!should_capture_surrounding_context(
            [100.0, 100.0, 900.0, 500.0], // 45%
            win
        ));
        assert!(!should_capture_surrounding_context(
            [0.0, 0.0, 1000.0, 1000.0], // 100%
            win
        ));
    }

    #[test]
    fn build_bundle_from_rgba_crops_target_thumb_and_optional_context_from_single_frame() {
        let mut frame = RgbaImage::from_pixel(2880, 1800, Rgba([20, 30, 45, 255]));
        for y in 200..300u32 {
            for x in 400..600u32 {
                frame.put_pixel(x, y, Rgba([10, 132, 255, 255]));
            }
        }
        let disp = sample_display_2x();
        let req = PointCaptureRequest {
            display_index: 0,
            selection_logical: [200.0, 100.0, 100.0, 50.0],
            window_logical: Some([50.0, 40.0, 900.0, 600.0]),
            pad_logical_px: 12.0,
            max_long_edge_px: 1568,
            max_context_long_edge_px: 1024,
            include_surrounding_context: true,
            run_ocr: true,
        };

        let bundle = build_bundle_from_rgba(
            &frame,
            &disp,
            &req,
            Some("  Launch review\n\t2:00 PM  ".to_string()),
        )
        .expect("bundle build should succeed");

        assert_eq!(bundle.target_width, 248);
        assert_eq!(bundle.target_height, 148);
        assert!(bundle.target_png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(bundle.thumb_width <= THUMB_MAX_WIDTH);
        assert!(bundle.thumb_height <= THUMB_MAX_HEIGHT);
        assert_eq!(
            bundle.thumb_rgba.len(),
            (bundle.thumb_width as usize) * (bundle.thumb_height as usize) * 4
        );
        assert!(bundle.context_png.as_ref().is_some_and(|p| p.starts_with(b"\x89PNG\r\n\x1a\n")));
        assert_eq!(bundle.context_width, 1024);
        assert!(bundle.context_height > 0 && bundle.context_height <= 1024);
        assert_eq!(bundle.ocr_text, "Launch review\n2:00 PM");
        assert!((bundle.scale_factor - 2.0).abs() < 0.01);

        // When selection covers >= 45% of window, surrounding context is skipped.
        let large_req = PointCaptureRequest {
            selection_logical: [50.0, 40.0, 800.0, 500.0],
            ..req
        };
        let large_bundle = build_bundle_from_rgba(&frame, &disp, &large_req, Some(String::new()))
            .expect("large bundle should succeed");
        assert!(large_bundle.context_png.is_none());
        assert_eq!(large_bundle.context_width, 0);
        assert_eq!(large_bundle.context_height, 0);
    }

    #[test]
    fn join_ocr_spans_sanitizes_control_characters_and_enforces_cap() {
        let spans = vec![
            OcrTextSpan {
                text: "  Row 1\t$42.00  ".to_string(),
                confidence: 0.99,
                bounds: [0, 0, 100, 20],
            },
            OcrTextSpan {
                text: "   \n\r ".to_string(),
                confidence: 0.5,
                bounds: [0, 20, 10, 10],
            },
            OcrTextSpan {
                text: "Row 2\nApproved".to_string(),
                confidence: 0.95,
                bounds: [0, 30, 100, 20],
            },
        ];
        assert_eq!(join_ocr_spans(&spans), "Row 1 $42.00\nRow 2 Approved");
    }

    #[test]
    fn select_display_for_point_capture_falls_back_by_selection_center() {
        let primary = sample_display_2x(); // logical [0, 0, 1440, 900]
        let secondary = DisplayInfoDto {
            display_id: 1,
            name: "External".to_string(),
            width: 1920,
            height: 1080,
            scale_factor_x100: 100,
            is_primary: false,
            is_virtual: false,
            refresh_hz: 60,
            origin_x: 1440,
            origin_y: 0,
            logical_width: 1920,
            logical_height: 1080,
            native_display_id: 2,
        };
        let displays = [primary, secondary];

        // Requested display_index 0 disagrees with selection center (2000, 300) on secondary -> pick display 1.
        let picked =
            select_display_for_point_capture(&displays, 0, [1900.0, 250.0, 200.0, 100.0])
                .expect("should fall back to display containing selection center");
        assert_eq!(picked.display_id, 1);

        // Matching display_index 0 with center inside primary -> stays on display 0.
        let picked_primary =
            select_display_for_point_capture(&displays, 0, [100.0, 100.0, 200.0, 120.0])
                .expect("should pick matching primary display");
        assert_eq!(picked_primary.display_id, 0);

        // Out-of-range index recovers by selection center on secondary display.
        let recovered =
            select_display_for_point_capture(&displays, 9, [1500.0, 100.0, 100.0, 100.0])
                .expect("should recover out-of-range display index by center");
        assert_eq!(recovered.display_id, 1);

        // Out-of-range index with off-screen selection returns error.
        assert!(
            select_display_for_point_capture(&displays, 9, [9000.0, 9000.0, 100.0, 100.0]).is_err()
        );
    }
}
