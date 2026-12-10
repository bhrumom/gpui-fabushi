//! MIT-clean, OS-native visual grounding helper combining:
//! - Accessibility semantic tree tokens (`AccessibilityNodeDto` / `WindowStateSnapshotDto`)
//! - Deterministic Set-of-Marks (SoM) indexed bounding boxes & pure-Rust annotation renderer
//! - OS-native OCR hooks (macOS Vision framework `VNRecognizeTextRequest`, honest capability
//!   degradation on platforms without a linked OS OCR daemon)
//! - Precision `crop_bounds` / `zoom` region cropper with bidirectional coordinate projection
//!
//! Strictly zero AGPL third-party perception dependencies (pure OS-native + MIT Rust).

use crate::capture::{CaptureFormat, downscale_rgba_if_needed, encode_rgba_image};
use crate::error::{EngineResult, RemoteEngineError};
use crate::is_headless_test_env;
use gpui_telegram_proto::{AccessibilityNodeDto, WindowStateSnapshotDto};
use image::{Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Hard upper bound on Set-of-Marks items emitted per grounded view.
pub const MAX_SOM_MARKS: usize = 256;
/// Hard upper bound on OS OCR text spans processed per frame.
pub const MAX_OCR_SPANS: usize = 512;
/// Hard upper bound on zoomed crop output dimension (prevents unbounded allocations).
pub const MAX_ZOOM_OUTPUT_DIMENSION: u32 = 2560;

/// Active OS-native OCR backend classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrBackendKind {
    MacOsVision,
    WindowsOcr,
    Custom,
    Unavailable,
}

impl OcrBackendKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MacOsVision => "macos_vision",
            Self::WindowsOcr => "windows_ocr",
            Self::Custom => "custom",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Self-describing OS OCR capability probe result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrCapabilities {
    pub supported: bool,
    pub backend: OcrBackendKind,
    pub backend_name: String,
    pub languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limitation: Option<String>,
}

/// Single OCR-detected text region in pixel coordinates `[x, y, width, height]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrTextSpan {
    pub text: String,
    pub confidence: f32,
    pub bounds: [i32; 4],
}

/// Pluggable MIT/OS-native OCR provider interface.
pub trait OcrProvider: Send + Sync {
    fn capabilities(&self) -> OcrCapabilities;
    fn recognize_rgba(&self, image: &RgbaImage) -> EngineResult<Vec<OcrTextSpan>>;
}

/// Default OS-native OCR provider:
/// - macOS: Vision framework (`VNRecognizeTextRequest` via `fabushi_vision_ocr_rgba`)
/// - Windows / Linux / headless: honest `Unavailable` degradation without fabricating text.
#[derive(Debug, Default)]
pub struct OsNativeOcrProvider;

impl OcrProvider for OsNativeOcrProvider {
    fn capabilities(&self) -> OcrCapabilities {
        probe_ocr_capabilities()
    }

    fn recognize_rgba(&self, image: &RgbaImage) -> EngineResult<Vec<OcrTextSpan>> {
        if is_headless_test_env() {
            return Err(RemoteEngineError::Unavailable(
                "OS-native OCR is disabled in headless test environment".to_string(),
            ));
        }

        #[cfg(target_os = "macos")]
        {
            macos_vision::recognize_rgba(image)
        }

        #[cfg(target_os = "windows")]
        {
            let _ = image;
            Err(RemoteEngineError::Unavailable(
                "Windows WinRT Media.Ocr is not linked in this build; using UIA semantic tree and SoM grounding"
                    .to_string(),
            ))
        }

        #[cfg(target_os = "linux")]
        {
            let _ = image;
            Err(RemoteEngineError::Unavailable(
                "Linux has no built-in OS OCR framework; using AT-SPI2 semantic tree and SoM grounding"
                    .to_string(),
            ))
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = image;
            Err(RemoteEngineError::Unavailable(format!(
                "OS-native OCR is unavailable on {}",
                std::env::consts::OS
            )))
        }
    }
}

/// Honestly probes OS-native OCR availability on the current host.
pub fn probe_ocr_capabilities() -> OcrCapabilities {
    if is_headless_test_env() {
        return OcrCapabilities {
            supported: false,
            backend: OcrBackendKind::Unavailable,
            backend_name: "headless_ocr_disabled".to_string(),
            languages: Vec::new(),
            limitation: Some(
                "OS-native OCR is disabled in headless test mode; inject a custom OcrProvider for deterministic OCR tests"
                    .to_string(),
            ),
        };
    }

    #[cfg(target_os = "macos")]
    {
        OcrCapabilities {
            supported: true,
            backend: OcrBackendKind::MacOsVision,
            backend_name: "macos_vision_vnrecognizetext".to_string(),
            languages: vec!["auto".to_string(), "en-US".to_string(), "zh-Hans".to_string()],
            limitation: None,
        }
    }

    #[cfg(target_os = "windows")]
    {
        OcrCapabilities {
            supported: false,
            backend: OcrBackendKind::WindowsOcr,
            backend_name: "windows_media_ocr_unlinked".to_string(),
            languages: Vec::new(),
            limitation: Some(
                "Windows WinRT Media.Ocr is not linked in this build; UIA + deterministic SoM grounding remains active"
                    .to_string(),
            ),
        }
    }

    #[cfg(target_os = "linux")]
    {
        OcrCapabilities {
            supported: false,
            backend: OcrBackendKind::Unavailable,
            backend_name: "linux_no_native_ocr".to_string(),
            languages: Vec::new(),
            limitation: Some(
                "Linux does not provide a built-in OS OCR daemon; AT-SPI2 + deterministic SoM grounding remains active"
                    .to_string(),
            ),
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        OcrCapabilities {
            supported: false,
            backend: OcrBackendKind::Unavailable,
            backend_name: "unsupported".to_string(),
            languages: Vec::new(),
            limitation: Some(format!("OS OCR unsupported on {}", std::env::consts::OS)),
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_vision {
    use super::*;
    use std::ffi::{CStr, c_char};

    const FABUSHI_SCK_OK: i32 = 0;
    const FABUSHI_SCK_UNAVAILABLE: i32 = 2;

    unsafe extern "C" {
        fn fabushi_sck_free_buffer(ptr: *mut u8);
        fn fabushi_vision_ocr_rgba(
            rgba_bytes: *const u8,
            rgba_len: usize,
            width: u32,
            height: u32,
            out_json: *mut *mut u8,
            out_len: *mut usize,
            err_buf: *mut c_char,
            err_buf_len: usize,
        ) -> i32;
    }

    #[derive(Deserialize)]
    struct VisionSpanJson {
        text: String,
        confidence: f32,
        bounds: [i32; 4],
    }

    pub fn recognize_rgba(image: &RgbaImage) -> EngineResult<Vec<OcrTextSpan>> {
        let width = image.width();
        let height = image.height();
        if width == 0 || height == 0 {
            return Ok(Vec::new());
        }
        let raw = image.as_raw();
        let mut out_ptr: *mut u8 = std::ptr::null_mut();
        let mut out_len: usize = 0;
        let mut err_buf = [0 as c_char; 512];

        let rc = unsafe {
            fabushi_vision_ocr_rgba(
                raw.as_ptr(),
                raw.len(),
                width,
                height,
                &mut out_ptr,
                &mut out_len,
                err_buf.as_mut_ptr(),
                err_buf.len(),
            )
        };

        if rc == FABUSHI_SCK_OK && !out_ptr.is_null() && out_len > 0 {
            let bytes = unsafe { std::slice::from_raw_parts(out_ptr, out_len) }.to_vec();
            unsafe { fabushi_sck_free_buffer(out_ptr) };
            let parsed: Vec<VisionSpanJson> = serde_json::from_slice(&bytes).map_err(|e| {
                RemoteEngineError::Other(format!("Vision OCR JSON parse error: {e}"))
            })?;
            return Ok(parsed
                .into_iter()
                .take(MAX_OCR_SPANS)
                .map(|s| OcrTextSpan {
                    text: s.text,
                    confidence: s.confidence.clamp(0.0, 1.0),
                    bounds: s.bounds,
                })
                .collect());
        }

        if !out_ptr.is_null() {
            unsafe { fabushi_sck_free_buffer(out_ptr) };
        }
        let nul_pos = err_buf.iter().position(|&c| c == 0).unwrap_or(err_buf.len());
        let err_msg = if nul_pos > 0 {
            unsafe { CStr::from_ptr(err_buf.as_ptr()) }
                .to_string_lossy()
                .into_owned()
        } else {
            format!("macOS Vision OCR failed with status {rc}")
        };

        if rc == FABUSHI_SCK_UNAVAILABLE {
            Err(RemoteEngineError::Unavailable(err_msg))
        } else {
            Err(RemoteEngineError::Other(err_msg))
        }
    }
}

/// Origin of a visual grounding mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroundingSource {
    Ax,
    Ocr,
    AxAndOcr,
}

impl GroundingSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ax => "ax",
            Self::Ocr => "ocr",
            Self::AxAndOcr => "ax+ocr",
        }
    }
}

/// Single deterministic Set-of-Marks (SoM) grounded UI element combining AX token & OCR metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroundingMark {
    pub mark_id: u32,
    pub source: GroundingSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_token: Option<String>,
    pub role: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Window-local (or crop-local when projected into a zoom crop) `[x, y, width, height]`.
    pub bounds: [i32; 4],
    /// Center coordinate `[cx, cy]` in the same coordinate space as `bounds`.
    pub center: [i32; 2],
    #[serde(default)]
    pub actions: Vec<String>,
    pub confidence: f32,
}

/// Request options for [`VisualGrounder::ground_window`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroundingOptions {
    pub max_marks: usize,
    pub include_ocr: bool,
    pub only_interactive_ax: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop_bounds: Option<[i32; 4]>,
    pub zoom_factor: f32,
    pub annotate_som_image: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_image_dimension: Option<u32>,
}

impl Default for GroundingOptions {
    fn default() -> Self {
        Self {
            max_marks: 128,
            include_ocr: true,
            only_interactive_ax: false,
            crop_bounds: None,
            zoom_factor: 1.0,
            annotate_som_image: true,
            max_image_dimension: Some(1280),
        }
    }
}

/// Parameters for precision region cropping and zooming (`crop_bounds` + `zoom`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ZoomCropRequest {
    /// Window-local logical `[x, y, width, height]` region to crop.
    pub crop_bounds: [i32; 4],
    /// Upscale zoom multiplier clamped to `1.0..=4.0`.
    pub zoom_factor: f32,
    /// Optional cap on output width/height (clamped to `64..=2560`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_dimension: Option<u32>,
    /// Whether to draw SoM boxes/indices directly onto the cropped image.
    pub annotate_marks: bool,
}

impl Default for ZoomCropRequest {
    fn default() -> Self {
        Self {
            crop_bounds: [0, 0, 320, 240],
            zoom_factor: 2.0,
            max_dimension: Some(1280),
            annotate_marks: true,
        }
    }
}

/// Output of [`crop_and_zoom_rgba`].
#[derive(Debug, Clone)]
pub struct ZoomCropResult {
    /// Effective clamped window-local logical crop rectangle `[x, y, w, h]`.
    pub crop_bounds: [i32; 4],
    /// Corresponding source pixel crop rectangle `[px, py, pw, ph]`.
    pub pixel_crop_bounds: [u32; 4],
    pub output_width: u32,
    pub output_height: u32,
    pub zoom_factor: f32,
    pub image: RgbaImage,
    /// Marks intersecting the crop, re-projected into output crop pixel/logical coordinates.
    pub marks_in_crop: Vec<GroundingMark>,
}

/// Combined visual grounding snapshot returned by [`VisualGrounder::ground_window`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroundedWindowView {
    pub snapshot_id: String,
    pub pid: u32,
    pub window_id: u64,
    pub window_bounds: [i32; 4],
    pub logical_width: u32,
    pub logical_height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop_bounds: Option<[i32; 4]>,
    pub zoom_factor: f32,
    pub ocr_backend: OcrBackendKind,
    pub ocr_used: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_limitation: Option<String>,
    pub marks: Vec<GroundingMark>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotated_frame_data_url: Option<String>,
    pub annotated_width: u32,
    pub annotated_height: u32,
}

impl GroundedWindowView {
    /// Formats a deterministic, compact prompt legend mapping SoM indices to AX tokens & bounds.
    pub fn format_legend(&self) -> String {
        let mut out = String::new();
        for mark in &self.marks {
            let token = mark.element_token.as_deref().unwrap_or("-");
            let label = mark.label.replace(['\n', '\r'], " ");
            out.push_str(&format!(
                "[#{}] {} \"{}\" token={} bounds=[{},{},{},{}] center=({},{}) src={}\n",
                mark.mark_id,
                mark.role,
                label,
                token,
                mark.bounds[0],
                mark.bounds[1],
                mark.bounds[2],
                mark.bounds[3],
                mark.center[0],
                mark.center[1],
                mark.source.as_str(),
            ));
        }
        out
    }

    /// Resolves a deterministic 1-based SoM mark index.
    pub fn mark_by_id(&self, mark_id: u32) -> Option<&GroundingMark> {
        self.marks.iter().find(|m| m.mark_id == mark_id)
    }
}

/// MIT/OS-native visual grounder fusing AX semantic trees, deterministic Set-of-Marks boxes,
/// OS-native OCR hooks, and precision `crop_bounds`/`zoom` inspection.
pub struct VisualGrounder {
    ocr_provider: Arc<dyn OcrProvider>,
}

impl Default for VisualGrounder {
    fn default() -> Self {
        Self::new()
    }
}

impl VisualGrounder {
    pub fn new() -> Self {
        Self {
            ocr_provider: Arc::new(OsNativeOcrProvider),
        }
    }

    pub fn with_ocr_provider(ocr_provider: Arc<dyn OcrProvider>) -> Self {
        Self { ocr_provider }
    }

    pub fn ocr_capabilities(&self) -> OcrCapabilities {
        self.ocr_provider.capabilities()
    }

    /// Produces a deterministic Set-of-Marks grounded view from an AX snapshot and optional
    /// single-window RGBA screenshot, applying optional OCR fusion and `crop_bounds`/`zoom`.
    pub fn ground_window(
        &self,
        snapshot: &WindowStateSnapshotDto,
        window_rgba: Option<&RgbaImage>,
        options: &GroundingOptions,
    ) -> EngineResult<GroundedWindowView> {
        let logical_w = snapshot
            .logical_width
            .max(snapshot.bounds[2].max(0) as u32)
            .max(1);
        let logical_h = snapshot
            .logical_height
            .max(snapshot.bounds[3].max(0) as u32)
            .max(1);
        let max_marks = options.max_marks.clamp(1, MAX_SOM_MARKS);

        let mut candidates: Vec<GroundingMark> = Vec::new();
        if let Some(root) = snapshot.tree.as_ref() {
            collect_ax_marks(
                root,
                snapshot.bounds,
                logical_w,
                logical_h,
                options.only_interactive_ax,
                &mut candidates,
            );
        }

        let ocr_caps = self.ocr_provider.capabilities();
        let mut ocr_used = false;
        let mut ocr_limitation = ocr_caps.limitation.clone();

        if options.include_ocr {
            if let Some(rgba) = window_rgba {
                match self.ocr_provider.recognize_rgba(rgba) {
                    Ok(spans) => {
                        ocr_used = true;
                        ocr_limitation = None;
                        let scale_x = f64::from(logical_w) / f64::from(rgba.width().max(1));
                        let scale_y = f64::from(logical_h) / f64::from(rgba.height().max(1));
                        fuse_ocr_spans(
                            &spans,
                            scale_x,
                            scale_y,
                            logical_w,
                            logical_h,
                            &mut candidates,
                        );
                    }
                    Err(RemoteEngineError::Unavailable(reason)) => {
                        ocr_limitation = Some(reason);
                    }
                    Err(err) => {
                        ocr_limitation = Some(err.to_string());
                    }
                }
            }
        }

        assign_deterministic_som_ids(&mut candidates, max_marks);

        let zoom_factor = if options.zoom_factor.is_finite() {
            options.zoom_factor.clamp(1.0, 4.0)
        } else {
            1.0
        };

        let mut effective_crop = options.crop_bounds;
        let mut final_marks = candidates;
        let mut annotated_url = None;
        let mut annotated_w = 0u32;
        let mut annotated_h = 0u32;

        if let Some(rgba) = window_rgba {
            if let Some(crop) = options.crop_bounds {
                let cropped = crop_and_zoom_rgba(
                    rgba,
                    Some([0, 0, logical_w as i32, logical_h as i32]),
                    &ZoomCropRequest {
                        crop_bounds: crop,
                        zoom_factor,
                        max_dimension: options.max_image_dimension,
                        annotate_marks: options.annotate_som_image,
                    },
                    &final_marks,
                )?;
                effective_crop = Some(cropped.crop_bounds);
                final_marks = cropped.marks_in_crop;
                annotated_w = cropped.output_width;
                annotated_h = cropped.output_height;
                let frame = encode_rgba_image(
                    cropped.image,
                    CaptureFormat::Jpeg { quality: 84 },
                    0,
                    snapshot.frame_id,
                )?;
                annotated_url = Some(frame.to_data_url());
            } else {
                let mut canvas = downscale_rgba_if_needed(
                    rgba.clone(),
                    options.max_image_dimension,
                    options.max_image_dimension,
                );
                if options.annotate_som_image {
                    render_som_annotated_image(&mut canvas, logical_w, logical_h, &final_marks);
                }
                annotated_w = canvas.width();
                annotated_h = canvas.height();
                let frame = encode_rgba_image(
                    canvas,
                    CaptureFormat::Jpeg { quality: 82 },
                    0,
                    snapshot.frame_id,
                )?;
                annotated_url = Some(frame.to_data_url());
            }
        } else if let Some(crop) = options.crop_bounds {
            // Even without pixels, deterministically filter and re-project marks inside crop_bounds.
            final_marks = project_marks_into_crop(
                &final_marks,
                crop,
                crop[2].max(1) as u32,
                crop[3].max(1) as u32,
            );
        }

        Ok(GroundedWindowView {
            snapshot_id: snapshot.snapshot_id.clone(),
            pid: snapshot.pid,
            window_id: snapshot.window_id,
            window_bounds: snapshot.bounds,
            logical_width: logical_w,
            logical_height: logical_h,
            crop_bounds: effective_crop,
            zoom_factor,
            ocr_backend: ocr_caps.backend,
            ocr_used,
            ocr_limitation,
            marks: final_marks,
            annotated_frame_data_url: annotated_url,
            annotated_width: annotated_w,
            annotated_height: annotated_h,
        })
    }
}

/// Crops `source` to window-local logical `req.crop_bounds`, applies bounded `zoom_factor`
/// upscaling, optionally renders SoM boxes, and re-projects intersecting marks into crop coords.
pub fn crop_and_zoom_rgba(
    source: &RgbaImage,
    window_bounds: Option<[i32; 4]>,
    req: &ZoomCropRequest,
    marks: &[GroundingMark],
) -> EngineResult<ZoomCropResult> {
    let [cx, cy, cw, ch] = req.crop_bounds;
    if cw <= 0 || ch <= 0 {
        return Err(RemoteEngineError::InvalidArgument(
            "crop_bounds width and height must be positive".to_string(),
        ));
    }
    let img_w = source.width();
    let img_h = source.height();
    if img_w == 0 || img_h == 0 {
        return Err(RemoteEngineError::InvalidArgument(
            "source RGBA image has zero dimensions".to_string(),
        ));
    }

    let (logical_w, logical_h) = match window_bounds {
        Some([_, _, ww, wh]) if ww > 0 && wh > 0 => (ww as u32, wh as u32),
        _ => (img_w, img_h),
    };
    let clamped_x = cx.clamp(0, (logical_w.saturating_sub(1)) as i32);
    let clamped_y = cy.clamp(0, (logical_h.saturating_sub(1)) as i32);
    let clamped_w = cw.min((logical_w as i32).saturating_sub(clamped_x)).max(1);
    let clamped_h = ch.min((logical_h as i32).saturating_sub(clamped_y)).max(1);
    let effective_crop = [clamped_x, clamped_y, clamped_w, clamped_h];

    let scale_x = f64::from(img_w) / f64::from(logical_w.max(1));
    let scale_y = f64::from(img_h) / f64::from(logical_h.max(1));
    let px0 = (f64::from(clamped_x) * scale_x)
        .floor()
        .clamp(0.0, f64::from(img_w.saturating_sub(1))) as u32;
    let py0 = (f64::from(clamped_y) * scale_y)
        .floor()
        .clamp(0.0, f64::from(img_h.saturating_sub(1))) as u32;
    let pw = ((f64::from(clamped_w) * scale_x).ceil().max(1.0) as u32)
        .min(img_w.saturating_sub(px0))
        .max(1);
    let ph = ((f64::from(clamped_h) * scale_y).ceil().max(1.0) as u32)
        .min(img_h.saturating_sub(py0))
        .max(1);

    let cropped = image::imageops::crop_imm(source, px0, py0, pw, ph).to_image();
    let zoom = if req.zoom_factor.is_finite() {
        req.zoom_factor.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let max_dim = req
        .max_dimension
        .unwrap_or(MAX_ZOOM_OUTPUT_DIMENSION)
        .clamp(64, MAX_ZOOM_OUTPUT_DIMENSION);

    let mut dst_w = (f64::from(pw) * f64::from(zoom)).round().max(1.0) as u32;
    let mut dst_h = (f64::from(ph) * f64::from(zoom)).round().max(1.0) as u32;
    let longest = dst_w.max(dst_h);
    if longest > max_dim {
        let down = f64::from(max_dim) / f64::from(longest);
        dst_w = (f64::from(dst_w) * down).round().max(1.0) as u32;
        dst_h = (f64::from(dst_h) * down).round().max(1.0) as u32;
    }

    let mut zoomed = if dst_w != pw || dst_h != ph {
        image::imageops::resize(&cropped, dst_w, dst_h, image::imageops::FilterType::Triangle)
    } else {
        cropped
    };

    let projected = project_marks_into_crop(marks, effective_crop, dst_w, dst_h);
    if req.annotate_marks && !projected.is_empty() {
        render_som_annotated_image(&mut zoomed, dst_w, dst_h, &projected);
    }

    Ok(ZoomCropResult {
        crop_bounds: effective_crop,
        pixel_crop_bounds: [px0, py0, pw, ph],
        output_width: dst_w,
        output_height: dst_h,
        zoom_factor: zoom,
        image: zoomed,
        marks_in_crop: projected,
    })
}

/// Maps a point `(local_x, local_y)` inside a zoomed crop image (`crop_w x crop_h`) back to
/// window-local logical coordinates using the crop's logical `crop_bounds`.
pub fn crop_local_to_window_coords(
    crop_bounds: [i32; 4],
    crop_w: u32,
    crop_h: u32,
    local_x: i32,
    local_y: i32,
) -> (i32, i32) {
    let [bx, by, bw, bh] = crop_bounds;
    let nx = f64::from(local_x.clamp(0, crop_w as i32)) / f64::from(crop_w.max(1));
    let ny = f64::from(local_y.clamp(0, crop_h as i32)) / f64::from(crop_h.max(1));
    let wx = bx + (nx * f64::from(bw.max(1))).round() as i32;
    let wy = by + (ny * f64::from(bh.max(1))).round() as i32;
    (wx, wy)
}

fn project_marks_into_crop(
    marks: &[GroundingMark],
    crop_bounds: [i32; 4],
    dst_w: u32,
    dst_h: u32,
) -> Vec<GroundingMark> {
    let [cx, cy, cw, ch] = crop_bounds;
    let cx2 = cx.saturating_add(cw);
    let cy2 = cy.saturating_add(ch);
    let scale_x = f64::from(dst_w.max(1)) / f64::from(cw.max(1));
    let scale_y = f64::from(dst_h.max(1)) / f64::from(ch.max(1));

    let mut out = Vec::new();
    for mark in marks {
        let [mx, my, mw, mh] = mark.bounds;
        let mx2 = mx.saturating_add(mw);
        let my2 = my.saturating_add(mh);
        let ix0 = mx.max(cx);
        let iy0 = my.max(cy);
        let ix1 = mx2.min(cx2);
        let iy1 = my2.min(cy2);
        if ix1 <= ix0 || iy1 <= iy0 {
            continue;
        }
        let lx = (f64::from(ix0 - cx) * scale_x).round() as i32;
        let ly = (f64::from(iy0 - cy) * scale_y).round() as i32;
        let lw = (f64::from(ix1 - ix0) * scale_x).round().max(1.0) as i32;
        let lh = (f64::from(iy1 - iy0) * scale_y).round().max(1.0) as i32;
        let mut cloned = mark.clone();
        cloned.bounds = [lx, ly, lw, lh];
        cloned.center = [lx + lw / 2, ly + lh / 2];
        out.push(cloned);
    }
    out
}

fn collect_ax_marks(
    node: &AccessibilityNodeDto,
    window_bounds: [i32; 4],
    logical_w: u32,
    logical_h: u32,
    only_interactive: bool,
    out: &mut Vec<GroundingMark>,
) {
    if out.len() >= MAX_SOM_MARKS * 2 {
        return;
    }

    if let Some([raw_x, raw_y, raw_w, raw_h]) = node.bounds {
        if raw_w >= 4 && raw_h >= 4 {
            // Convert screen-absolute AX bounds to window-local when window origin is offset.
            let (lx, ly) = if (window_bounds[0] != 0 || window_bounds[1] != 0)
                && raw_x >= window_bounds[0].saturating_sub(4)
                && raw_y >= window_bounds[1].saturating_sub(4)
                && raw_x <= window_bounds[0].saturating_add(logical_w as i32 + 4)
                && raw_y <= window_bounds[1].saturating_add(logical_h as i32 + 4)
            {
                (raw_x - window_bounds[0], raw_y - window_bounds[1])
            } else {
                (raw_x, raw_y)
            };

            let clipped_x = lx.clamp(0, logical_w as i32);
            let clipped_y = ly.clamp(0, logical_h as i32);
            let clipped_w = raw_w
                .min((logical_w as i32).saturating_sub(clipped_x))
                .max(0);
            let clipped_h = raw_h
                .min((logical_h as i32).saturating_sub(clipped_y))
                .max(0);

            let is_container = is_container_role(&node.role) && !node.children.is_empty();
            let interactive = is_interactive_node(node);
            let has_text = node
                .name
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || node
                    .value
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());

            let include = if only_interactive {
                interactive && !is_container
            } else {
                !is_container && (interactive || has_text)
            };

            if include && clipped_w >= 4 && clipped_h >= 4 {
                let label = node
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        node.value
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or("")
                    .to_string();
                let mut actions = node.actions.clone();
                actions.extend(node.custom_actions.iter().cloned());
                out.push(GroundingMark {
                    mark_id: 0,
                    source: GroundingSource::Ax,
                    element_token: node.element_token.clone(),
                    role: node.role.clone(),
                    label,
                    value: node.value.clone(),
                    bounds: [clipped_x, clipped_y, clipped_w, clipped_h],
                    center: [clipped_x + clipped_w / 2, clipped_y + clipped_h / 2],
                    actions,
                    confidence: 1.0,
                });
            }
        }
    }

    for child in &node.children {
        collect_ax_marks(
            child,
            window_bounds,
            logical_w,
            logical_h,
            only_interactive,
            out,
        );
    }
}

fn is_container_role(role: &str) -> bool {
    let low = role.to_ascii_lowercase();
    matches!(
        low.as_str(),
        "axwindow"
            | "axapplication"
            | "axgroup"
            | "axscrollarea"
            | "axsplitgroup"
            | "window"
            | "application"
            | "pane"
            | "panel"
            | "frame"
            | "filler"
    )
}

fn is_interactive_node(node: &AccessibilityNodeDto) -> bool {
    if !node.actions.is_empty() || !node.custom_actions.is_empty() {
        return true;
    }
    let low = node.role.to_ascii_lowercase();
    low.contains("button")
        || low.contains("text")
        || low.contains("edit")
        || low.contains("check")
        || low.contains("radio")
        || low.contains("link")
        || low.contains("menu")
        || low.contains("tab")
        || low.contains("combo")
        || low.contains("slider")
        || low.contains("switch")
}

fn fuse_ocr_spans(
    spans: &[OcrTextSpan],
    scale_x: f64,
    scale_y: f64,
    logical_w: u32,
    logical_h: u32,
    marks: &mut Vec<GroundingMark>,
) {
    for span in spans.iter().take(MAX_OCR_SPANS) {
        let text = span.text.trim();
        if text.is_empty() {
            continue;
        }
        let [px, py, pw, ph] = span.bounds;
        if pw <= 0 || ph <= 0 {
            continue;
        }
        let lx = (f64::from(px) * scale_x).round().max(0.0) as i32;
        let ly = (f64::from(py) * scale_y).round().max(0.0) as i32;
        let lw = ((f64::from(pw) * scale_x).round().max(1.0) as i32)
            .min((logical_w as i32).saturating_sub(lx))
            .max(1);
        let lh = ((f64::from(ph) * scale_y).round().max(1.0) as i32)
            .min((logical_h as i32).saturating_sub(ly))
            .max(1);
        let span_bounds = [lx, ly, lw, lh];
        let span_center = [lx + lw / 2, ly + lh / 2];

        // Match against an existing AX mark if OCR center falls inside or IoU >= 0.35.
        let mut matched_idx = None;
        let mut best_score = 0.0f32;
        for (idx, mark) in marks.iter().enumerate() {
            if mark.source == GroundingSource::Ocr {
                continue;
            }
            let iou = rect_iou(mark.bounds, span_bounds);
            let center_in = point_in_rect(span_center, mark.bounds);
            let score = if center_in { iou.max(0.5) } else { iou };
            if score >= 0.35 && score > best_score {
                best_score = score;
                matched_idx = Some(idx);
            }
        }

        if let Some(idx) = matched_idx {
            let mark = &mut marks[idx];
            mark.source = GroundingSource::AxAndOcr;
            if mark.label.is_empty() {
                mark.label = text.to_string();
            }
        } else if marks.len() < MAX_SOM_MARKS * 2 {
            marks.push(GroundingMark {
                mark_id: 0,
                source: GroundingSource::Ocr,
                element_token: None,
                role: "OcrText".to_string(),
                label: text.to_string(),
                value: None,
                bounds: span_bounds,
                center: span_center,
                actions: vec!["click".to_string()],
                confidence: span.confidence.clamp(0.0, 1.0),
            });
        }
    }
}

fn assign_deterministic_som_ids(marks: &mut Vec<GroundingMark>, max_marks: usize) {
    // Stable row-major sort (8px vertical buckets for natural reading order).
    marks.sort_by(|a, b| {
        let row_a = a.bounds[1].div_euclid(8);
        let row_b = b.bounds[1].div_euclid(8);
        row_a
            .cmp(&row_b)
            .then_with(|| a.bounds[0].cmp(&b.bounds[0]))
            .then_with(|| a.bounds[1].cmp(&b.bounds[1]))
            .then_with(|| a.role.cmp(&b.role))
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.element_token.cmp(&b.element_token))
    });

    // Deduplicate near-identical overlapping boxes with the same label.
    let mut deduped: Vec<GroundingMark> = Vec::with_capacity(marks.len().min(max_marks));
    for mark in marks.drain(..) {
        let duplicate = deduped.iter().any(|existing| {
            existing.label == mark.label && rect_iou(existing.bounds, mark.bounds) >= 0.92
        });
        if !duplicate {
            deduped.push(mark);
            if deduped.len() >= max_marks {
                break;
            }
        }
    }

    for (idx, mark) in deduped.iter_mut().enumerate() {
        mark.mark_id = (idx + 1) as u32;
    }
    *marks = deduped;
}

fn point_in_rect(pt: [i32; 2], rect: [i32; 4]) -> bool {
    pt[0] >= rect[0]
        && pt[1] >= rect[1]
        && pt[0] <= rect[0].saturating_add(rect[2])
        && pt[1] <= rect[1].saturating_add(rect[3])
}

fn rect_iou(a: [i32; 4], b: [i32; 4]) -> f32 {
    let ax1 = a[0].saturating_add(a[2]);
    let ay1 = a[1].saturating_add(a[3]);
    let bx1 = b[0].saturating_add(b[2]);
    let by1 = b[1].saturating_add(b[3]);
    let ix0 = a[0].max(b[0]);
    let iy0 = a[1].max(b[1]);
    let ix1 = ax1.min(bx1);
    let iy1 = ay1.min(by1);
    if ix1 <= ix0 || iy1 <= iy0 {
        return 0.0;
    }
    let inter = f64::from(ix1 - ix0) * f64::from(iy1 - iy0);
    let area_a = f64::from(a[2].max(0)) * f64::from(a[3].max(0));
    let area_b = f64::from(b[2].max(0)) * f64::from(b[3].max(0));
    let union = area_a + area_b - inter;
    if union <= 0.0 {
        0.0
    } else {
        (inter / union) as f32
    }
}

/// Draws crisp deterministic Set-of-Marks bounding boxes and numbered badges onto `canvas`.
pub fn render_som_annotated_image(
    canvas: &mut RgbaImage,
    logical_w: u32,
    logical_h: u32,
    marks: &[GroundingMark],
) {
    let img_w = canvas.width();
    let img_h = canvas.height();
    if img_w < 8 || img_h < 8 || marks.is_empty() {
        return;
    }
    let sx = f64::from(img_w) / f64::from(logical_w.max(1));
    let sy = f64::from(img_h) / f64::from(logical_h.max(1));

    for mark in marks {
        let color = match mark.source {
            GroundingSource::Ax => Rgba([37, 99, 235, 255]),        // cobalt blue
            GroundingSource::Ocr => Rgba([234, 88, 12, 255]),       // vivid orange
            GroundingSource::AxAndOcr => Rgba([16, 185, 129, 255]), // emerald
        };
        let x0 = (f64::from(mark.bounds[0].max(0)) * sx).round() as u32;
        let y0 = (f64::from(mark.bounds[1].max(0)) * sy).round() as u32;
        let w = (f64::from(mark.bounds[2].max(1)) * sx).round().max(2.0) as u32;
        let h = (f64::from(mark.bounds[3].max(1)) * sy).round().max(2.0) as u32;
        if x0 >= img_w || y0 >= img_h {
            continue;
        }
        let x1 = (x0 + w).min(img_w - 1);
        let y1 = (y0 + h).min(img_h - 1);

        draw_rect_border(canvas, x0, y0, x1, y1, color);
        draw_mark_badge(canvas, x0, y0, mark.mark_id, color);
    }
}

fn draw_rect_border(canvas: &mut RgbaImage, x0: u32, y0: u32, x1: u32, y1: u32, color: Rgba<u8>) {
    let (w, h) = (canvas.width(), canvas.height());
    for thickness in 0..2u32 {
        let tx0 = x0.saturating_add(thickness).min(w - 1);
        let ty0 = y0.saturating_add(thickness).min(h - 1);
        let tx1 = x1.saturating_sub(thickness);
        let ty1 = y1.saturating_sub(thickness);
        if tx0 > tx1 || ty0 > ty1 {
            break;
        }
        for x in tx0..=tx1 {
            canvas.put_pixel(x, ty0, color);
            canvas.put_pixel(x, ty1, color);
        }
        for y in ty0..=ty1 {
            canvas.put_pixel(tx0, y, color);
            canvas.put_pixel(tx1, y, color);
        }
    }
}

/// Minimal 3x5 bitmap glyphs for digits `0`..`9` (15 bits, MSB = top-left).
const DIGIT_GLYPHS_3X5: [u16; 10] = [
    0b111_101_101_101_111, // 0
    0b010_110_010_010_111, // 1
    0b111_001_111_100_111, // 2
    0b111_001_111_001_111, // 3
    0b101_101_111_001_001, // 4
    0b111_100_111_001_111, // 5
    0b111_100_111_101_111, // 6
    0b111_001_001_010_010, // 7
    0b111_101_111_101_111, // 8
    0b111_101_111_001_111, // 9
];

fn draw_mark_badge(canvas: &mut RgbaImage, x0: u32, y0: u32, mark_id: u32, bg: Rgba<u8>) {
    let text = mark_id.to_string();
    let digit_count = text.len() as u32;
    let badge_w = digit_count * 4 + 3;
    let badge_h = 9u32;
    let (img_w, img_h) = (canvas.width(), canvas.height());
    let bx = x0.min(img_w.saturating_sub(badge_w));
    let by = y0.min(img_h.saturating_sub(badge_h));

    for dy in 0..badge_h {
        for dx in 0..badge_w {
            if bx + dx < img_w && by + dy < img_h {
                canvas.put_pixel(bx + dx, by + dy, bg);
            }
        }
    }

    let white = Rgba([255, 255, 255, 255]);
    for (idx, ch) in text.bytes().enumerate() {
        let Some(digit) = ch.checked_sub(b'0').filter(|&d| d < 10) else {
            continue;
        };
        let glyph = DIGIT_GLYPHS_3X5[digit as usize];
        let gx = bx + 2 + (idx as u32) * 4;
        let gy = by + 2;
        for row in 0..5u32 {
            for col in 0..3u32 {
                let bit = 14 - (row * 3 + col);
                if ((glyph >> bit) & 1) == 1 && gx + col < img_w && gy + row < img_h {
                    canvas.put_pixel(gx + col, gy + row, white);
                }
            }
        }
    }
}
