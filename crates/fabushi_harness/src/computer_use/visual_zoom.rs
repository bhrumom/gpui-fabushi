//! Lossless visual zoom/crop grounding (`zoom_screenshot`) with exact coordinate remapping.
//!
//! Solves dense UI / tiny icon / CAD targeting without inflating full-screen VLM resolution:
//! - Strictly rejects zooming a prior zoomed image (`source_is_zoom = true`).
//! - Guards against decompression bombs (`MAX_ZOOM_SOURCE_PIXELS = 64 MP`) and oversized output
//!   dimensions (`MAX_ZOOM_OUTPUT_DIM = 2048`).
//! - Performs exact RGBA crop + Lanczos3 PNG resize and emits deterministic coordinate remapping
//!   (`orig_x = origin_x + crop_x * scale_x`, `orig_y = origin_y + crop_y * scale_y`).
//! - Explicitly tags results `retained_evidence_only = true` so callers know a zoomed image is
//!   visual evidence rather than a fresh mutable `state_id`.

use std::io::Cursor;

use image::imageops::FilterType;
use image::{ImageFormat, ImageReader};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Hard decompression-bomb pixel ceiling on source screenshots (64 megapixels).
pub const MAX_ZOOM_SOURCE_PIXELS: u64 = 67_108_864;
/// Default zoomed output width in pixels.
pub const DEFAULT_ZOOM_OUTPUT_WIDTH: u32 = 1_024;
/// Hard ceiling on either zoomed output dimension (`width` or `height`).
pub const MAX_ZOOM_OUTPUT_DIM: u32 = 2_048;

/// Input request specifying the crop rectangle in original screenshot pixels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoomScreenshotRequest {
    pub observation_id: String,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    #[serde(default = "default_zoom_output_width")]
    pub output_width: u32,
    #[serde(default)]
    pub source_is_zoom: bool,
}

fn default_zoom_output_width() -> u32 {
    DEFAULT_ZOOM_OUTPUT_WIDTH
}

/// Deterministic coordinate transform from cropped/resized pixel coordinates back to original
/// screenshot pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ZoomCoordinateMapping {
    pub origin_x: u32,
    pub origin_y: u32,
    pub crop_width: u32,
    pub crop_height: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub original_pixels_per_crop_pixel_x: f64,
    pub original_pixels_per_crop_pixel_y: f64,
}

impl ZoomCoordinateMapping {
    /// Remaps `(crop_x, crop_y)` in the zoomed image back to original screenshot pixels.
    pub fn map_to_original(&self, crop_x: f64, crop_y: f64) -> (f64, f64) {
        let orig_x = (self.origin_x as f64) + crop_x * self.original_pixels_per_crop_pixel_x;
        let orig_y = (self.origin_y as f64) + crop_y * self.original_pixels_per_crop_pixel_y;
        (orig_x, orig_y)
    }
}

/// Output of [`zoom_screenshot_png`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ZoomScreenshotResult {
    pub source_observation_id: String,
    pub original_width: u32,
    pub original_height: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub coordinate_mapping: ZoomCoordinateMapping,
    /// Always `true`: a zoomed crop is retained visual evidence, never a fresh mutable `state_id`.
    pub retained_evidence_only: bool,
    pub png_bytes: Vec<u8>,
}

/// Errors produced during visual zoom/crop validation and PNG processing.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum VisualZoomError {
    #[error("zoom_of_zoom_forbidden: cannot zoom an image produced by `zoom_screenshot`")]
    ZoomOfZoomForbidden,
    #[error("invalid_crop_rect: {reason}")]
    InvalidCropRect { reason: String },
    #[error("invalid_output_dimensions: {reason}")]
    InvalidOutputDimensions { reason: String },
    #[error("source_image_too_large: {pixels} pixels exceeds limit {max_pixels}")]
    SourceImageTooLarge { pixels: u64, max_pixels: u64 },
    #[error("invalid_image_payload: {reason}")]
    InvalidImage { reason: String },
}

/// Inspects PNG IHDR dimensions (`width`, `height`) directly from raw bytes without full decode.
pub fn parse_png_ihdr_dimensions(png_bytes: &[u8]) -> Result<(u32, u32), VisualZoomError> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if png_bytes.len() < 24 || &png_bytes[..8] != PNG_SIG || &png_bytes[12..16] != b"IHDR" {
        return Err(VisualZoomError::InvalidImage {
            reason: "payload is not a valid PNG with IHDR header".to_string(),
        });
    }
    let width = u32::from_be_bytes([png_bytes[16], png_bytes[17], png_bytes[18], png_bytes[19]]);
    let height = u32::from_be_bytes([png_bytes[20], png_bytes[21], png_bytes[22], png_bytes[23]]);
    if width == 0 || height == 0 {
        return Err(VisualZoomError::InvalidImage {
            reason: "PNG IHDR contains zero width or height".to_string(),
        });
    }
    Ok((width, height))
}

/// Crops `(x, y, width, height)` from a source PNG/JPEG/WebP image and resizes with `Lanczos3`
/// to `output_width`, returning PNG bytes plus exact coordinate remapping metadata.
pub fn zoom_screenshot_png(
    source_bytes: &[u8],
    req: &ZoomScreenshotRequest,
) -> Result<ZoomScreenshotResult, VisualZoomError> {
    if req.source_is_zoom {
        return Err(VisualZoomError::ZoomOfZoomForbidden);
    }
    if req.width == 0 || req.height == 0 {
        return Err(VisualZoomError::InvalidCropRect {
            reason: "crop width and height must be positive".to_string(),
        });
    }
    if req.output_width == 0 || req.output_width > MAX_ZOOM_OUTPUT_DIM {
        return Err(VisualZoomError::InvalidOutputDimensions {
            reason: format!("output_width ({}) must be in 1..={MAX_ZOOM_OUTPUT_DIM}", req.output_width),
        });
    }

    let reader = ImageReader::new(Cursor::new(source_bytes))
        .with_guessed_format()
        .map_err(|e| VisualZoomError::InvalidImage {
            reason: e.to_string(),
        })?;
    let (orig_w, orig_h) = reader
        .into_dimensions()
        .map_err(|e| VisualZoomError::InvalidImage {
            reason: e.to_string(),
        })?;
    let total_pixels = (orig_w as u64).saturating_mul(orig_h as u64);
    if total_pixels == 0 || total_pixels > MAX_ZOOM_SOURCE_PIXELS {
        return Err(VisualZoomError::SourceImageTooLarge {
            pixels: total_pixels,
            max_pixels: MAX_ZOOM_SOURCE_PIXELS,
        });
    }

    let end_x = req.x.checked_add(req.width).ok_or_else(|| {
        VisualZoomError::InvalidCropRect {
            reason: "x + width overflowed u32".to_string(),
        }
    })?;
    let end_y = req.y.checked_add(req.height).ok_or_else(|| {
        VisualZoomError::InvalidCropRect {
            reason: "y + height overflowed u32".to_string(),
        }
    })?;
    if end_x > orig_w || end_y > orig_h {
        return Err(VisualZoomError::InvalidCropRect {
            reason: format!(
                "crop rect ({},{})..({},{}) exceeds image bounds {}x{}",
                req.x, req.y, end_x, end_y, orig_w, orig_h
            ),
        });
    }

    let out_h_raw = ((req.height as f64) * (req.output_width as f64) / (req.width as f64))
        .round()
        .max(1.0);
    if out_h_raw > (MAX_ZOOM_OUTPUT_DIM as f64) {
        return Err(VisualZoomError::InvalidOutputDimensions {
            reason: format!(
                "computed output_height ({out_h_raw}) exceeds max {MAX_ZOOM_OUTPUT_DIM}"
            ),
        });
    }
    let output_height = out_h_raw as u32;

    let img = image::load_from_memory(source_bytes).map_err(|e| VisualZoomError::InvalidImage {
        reason: e.to_string(),
    })?;
    let cropped = img.crop_imm(req.x, req.y, req.width, req.height);
    let resized = cropped.resize_exact(req.output_width, output_height, FilterType::Lanczos3);

    let mut png_out = Vec::new();
    resized
        .write_to(&mut Cursor::new(&mut png_out), ImageFormat::Png)
        .map_err(|e| VisualZoomError::InvalidImage {
            reason: format!("PNG encode failed: {e}"),
        })?;

    let mapping = ZoomCoordinateMapping {
        origin_x: req.x,
        origin_y: req.y,
        crop_width: req.width,
        crop_height: req.height,
        output_width: req.output_width,
        output_height,
        original_pixels_per_crop_pixel_x: (req.width as f64) / (req.output_width as f64),
        original_pixels_per_crop_pixel_y: (req.height as f64) / (output_height as f64),
    };

    Ok(ZoomScreenshotResult {
        source_observation_id: req.observation_id.clone(),
        original_width: orig_w,
        original_height: orig_h,
        output_width: req.output_width,
        output_height,
        coordinate_mapping: mapping,
        retained_evidence_only: true,
        png_bytes: png_out,
    })
}
