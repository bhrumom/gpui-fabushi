//! Aspect-ratio-aware viewport geometry and normalized Retina / multi-monitor pointer mapping.

use gpui_telegram_proto::remote_control_contracts::DisplayInfoDto;

/// Viewport scaling and window presentation mode for the remote desktop canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewportFitMode {
    /// Scales the remote desktop to fit within the canvas while preserving aspect ratio.
    #[default]
    Fit,
    /// Renders at native 1:1 logical resolution centered (or scrollable) inside the canvas.
    NativeOneToOne,
    /// Fullscreen window mode with aspect-preserving fit.
    Fullscreen,
}

/// Exact pixel rectangle of the rendered remote frame inside the local viewport.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderedImageRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Remote display coordinate-space metadata used for Retina and multi-monitor projection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayMappingSpec {
    pub display_id: u32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub logical_width: f32,
    pub logical_height: f32,
    pub physical_width: f32,
    pub physical_height: f32,
    pub scale_factor: f32,
}

impl DisplayMappingSpec {
    pub fn from_explicit(
        display_id: u32,
        origin_x: i32,
        origin_y: i32,
        logical_width: u32,
        logical_height: u32,
        physical_width: u32,
        physical_height: u32,
        scale_factor_x100: u32,
    ) -> Self {
        let scale = (scale_factor_x100.max(50) as f32) / 100.0;
        let phys_w = physical_width.max(64) as f32;
        let phys_h = physical_height.max(64) as f32;
        let log_w = if logical_width >= 64 {
            logical_width as f32
        } else {
            (phys_w / scale).max(64.0)
        };
        let log_h = if logical_height >= 64 {
            logical_height as f32
        } else {
            (phys_h / scale).max(64.0)
        };
        Self {
            display_id,
            origin_x,
            origin_y,
            logical_width: log_w,
            logical_height: log_h,
            physical_width: phys_w,
            physical_height: phys_h,
            scale_factor: scale,
        }
    }

    pub fn from_display_info(info: &DisplayInfoDto) -> Self {
        let scale_x100 = if info.scale_factor_x100 >= 50 {
            info.scale_factor_x100
        } else {
            100
        };
        Self::from_explicit(
            info.display_id,
            info.origin_x,
            info.origin_y,
            info.logical_width,
            info.logical_height,
            info.width,
            info.height,
            scale_x100,
        )
    }

    pub fn from_fallback_resolution(display_id: u32, resolution: &str) -> Self {
        let (w, h) = parse_resolution_dims(resolution).unwrap_or((1920.0, 1080.0));
        Self {
            display_id,
            origin_x: 0,
            origin_y: 0,
            logical_width: w,
            logical_height: h,
            physical_width: w,
            physical_height: h,
            scale_factor: 1.0,
        }
    }
}

/// Mapped normalized and logical desktop coordinates produced from a local pointer event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormalizedPointerCoords {
    pub nx: f32,
    pub ny: f32,
    pub logical_x: i32,
    pub logical_y: i32,
    pub display_id: u32,
    pub inside_frame: bool,
}

/// Parses `"1920x1080 @ 60Hz"`, `"2560×1440"`, etc. into `(width, height)`.
pub fn parse_resolution_dims(raw: &str) -> Option<(f32, f32)> {
    let token = raw.split_whitespace().next()?;
    let (w_str, h_str) = token
        .split_once('x')
        .or_else(|| token.split_once('X'))
        .or_else(|| token.split_once('×'))?;
    let w: f32 = w_str.trim().parse().ok()?;
    let h: f32 = h_str.trim().parse().ok()?;
    if w >= 64.0 && h >= 64.0 {
        Some((w, h))
    } else {
        None
    }
}

/// Computes the exact rendered frame rectangle inside a viewport of `(vp_width, vp_height)`.
pub fn compute_rendered_image_rect(
    vp_width: f32,
    vp_height: f32,
    remote_width: f32,
    remote_height: f32,
    fit_mode: ViewportFitMode,
) -> RenderedImageRect {
    let bw = vp_width.max(1.0);
    let bh = vp_height.max(1.0);
    let rw = remote_width.max(1.0);
    let rh = remote_height.max(1.0);

    match fit_mode {
        ViewportFitMode::NativeOneToOne => {
            let x = if bw > rw { (bw - rw) * 0.5 } else { 0.0 };
            let y = if bh > rh { (bh - rh) * 0.5 } else { 0.0 };
            RenderedImageRect {
                x,
                y,
                width: rw,
                height: rh,
            }
        }
        ViewportFitMode::Fit | ViewportFitMode::Fullscreen => {
            let remote_aspect = rw / rh;
            let vp_aspect = bw / bh;
            if vp_aspect > remote_aspect {
                let w = bh * remote_aspect;
                RenderedImageRect {
                    x: (bw - w) * 0.5,
                    y: 0.0,
                    width: w,
                    height: bh,
                }
            } else {
                let h = bw / remote_aspect;
                RenderedImageRect {
                    x: 0.0,
                    y: (bh - h) * 0.5,
                    width: bw,
                    height: h,
                }
            }
        }
    }
}

/// Projects a local window pointer position `(pos_x, pos_y)` into normalized `0.0..=1.0`
/// coordinates and exact remote display logical coordinates `(logical_x, logical_y)`.
pub fn map_viewport_point_to_remote(
    pos_x: f32,
    pos_y: f32,
    vp_origin_x: f32,
    vp_origin_y: f32,
    vp_width: f32,
    vp_height: f32,
    display: &DisplayMappingSpec,
    fit_mode: ViewportFitMode,
) -> NormalizedPointerCoords {
    let rect = compute_rendered_image_rect(
        vp_width,
        vp_height,
        display.logical_width,
        display.logical_height,
        fit_mode,
    );
    let local_x = pos_x - vp_origin_x;
    let local_y = pos_y - vp_origin_y;
    let rel_x = local_x - rect.x;
    let rel_y = local_y - rect.y;
    let inside_frame =
        rel_x >= 0.0 && rel_x <= rect.width && rel_y >= 0.0 && rel_y <= rect.height;
    let nx = (rel_x / rect.width.max(1.0)).clamp(0.0, 1.0);
    let ny = (rel_y / rect.height.max(1.0)).clamp(0.0, 1.0);
    let logical_x = display.origin_x + (nx * display.logical_width).round() as i32;
    let logical_y = display.origin_y + (ny * display.logical_height).round() as i32;
    NormalizedPointerCoords {
        nx,
        ny,
        logical_x,
        logical_y,
        display_id: display.display_id,
        inside_frame,
    }
}
