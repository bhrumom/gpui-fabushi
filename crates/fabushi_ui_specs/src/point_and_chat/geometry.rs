//! Pure display coordinate math, HiDPI pixel conversion, drag-threshold checks,
//! surrounding-context heuristics, and viewport-clamped popover placement for
//! Fabushi Point and Chat.

use serde::{Deserialize, Serialize};

use super::{DRAG_THRESHOLD_PX, POPOVER_ANCHOR_GAP_PX};

/// Bottom margin (logical px) used when neither below- nor above-selection placement fits.
const FALLBACK_BOTTOM_MARGIN_PX: f32 = 24.0;

/// Selection-to-window area ratio below which surrounding window context is included.
const SURROUNDING_CONTEXT_AREA_RATIO_LIMIT: f32 = 0.45;

/// Logical screen-space rectangle (`x`, `y` top-left origin, non-negative `width`, `height`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ScreenRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl ScreenRect {
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn from_array(rect: [f32; 4]) -> Self {
        Self {
            x: rect[0],
            y: rect[1],
            width: rect[2],
            height: rect[3],
        }
    }

    pub fn to_array(&self) -> [f32; 4] {
        [self.x, self.y, self.width, self.height]
    }

    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.width * 0.5, self.y + self.height * 0.5)
    }

    pub fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
    }

    pub fn area(&self) -> f32 {
        if self.is_valid() {
            self.width * self.height
        } else {
            0.0
        }
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.is_valid()
            && x.is_finite()
            && y.is_finite()
            && x >= self.x
            && x <= self.right()
            && y >= self.y
            && y <= self.bottom()
    }

    /// Clamps (intersects) this rectangle against `bounds`.
    pub fn clamp_to(&self, bounds: ScreenRect) -> ScreenRect {
        if !bounds.is_valid() {
            return ScreenRect::default();
        }
        if !self.x.is_finite()
            || !self.y.is_finite()
            || !self.width.is_finite()
            || !self.height.is_finite()
            || self.width <= 0.0
            || self.height <= 0.0
        {
            return ScreenRect::new(bounds.x, bounds.y, 0.0, 0.0);
        }
        let x0 = self.x.max(bounds.x);
        let y0 = self.y.max(bounds.y);
        let x1 = self.right().min(bounds.right());
        let y1 = self.bottom().min(bounds.bottom());
        ScreenRect {
            x: x0.min(bounds.right()),
            y: y0.min(bounds.bottom()),
            width: (x1 - x0).max(0.0),
            height: (y1 - y0).max(0.0),
        }
    }

    /// Builds a normalized non-negative rectangle from any two opposite corner points.
    pub fn from_two_points(x0: f32, y0: f32, x1: f32, y1: f32) -> ScreenRect {
        if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
            return ScreenRect::default();
        }
        let min_x = x0.min(x1);
        let min_y = y0.min(y1);
        let max_x = x0.max(x1);
        let max_y = y0.max(y1);
        ScreenRect {
            x: min_x,
            y: min_y,
            width: (max_x - min_x).max(0.0),
            height: (max_y - min_y).max(0.0),
        }
    }

    /// Expands this rectangle uniformly on all four sides by `pad` and clamps into `bounds`.
    pub fn pad_and_clamp(&self, pad: f32, bounds: ScreenRect) -> ScreenRect {
        if !self.is_valid() {
            return ScreenRect::default();
        }
        let p = if pad.is_finite() && pad > 0.0 {
            pad
        } else {
            0.0
        };
        let expanded = ScreenRect {
            x: self.x - p,
            y: self.y - p,
            width: self.width + p * 2.0,
            height: self.height + p * 2.0,
        };
        expanded.clamp_to(bounds)
    }

    /// Converts logical coordinates into physical pixel `[x, y, width, height]`,
    /// rounding outward (`floor` on origin, `ceil` on far edge) so sub-pixel selections
    /// never clip edges on Retina / fractional-DPI monitors.
    pub fn to_physical_px(&self, scale_factor: f32) -> [i32; 4] {
        if !self.is_valid() {
            return [0, 0, 0, 0];
        }
        let sf = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let x0 = (self.x * sf).floor() as i32;
        let y0 = (self.y * sf).floor() as i32;
        let x1 = (self.right() * sf).ceil() as i32;
        let y1 = (self.bottom() * sf).ceil() as i32;
        [x0, y0, (x1 - x0).max(0), (y1 - y0).max(0)]
    }
}

/// Logical geometry and scale factor for a connected physical display.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DisplayViewport {
    pub display_index: usize,
    pub bounds: ScreenRect,
    pub work_area: ScreenRect,
    pub scale_factor: f32,
}

/// Computed logical bounds for the anchored Point and Chat floating popover.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PopoverPlacement {
    pub bounds: ScreenRect,
    pub placed_above: bool,
}

/// Computes an anchored popover placement clamped strictly inside `viewport.work_area`:
/// 1. 8px below `selection`, left-aligned with `selection.x` (clamped horizontally).
/// 2. If below overflows `work_area.bottom()`, flip 8px above `selection`.
/// 3. If neither fits (e.g. tall or full-screen selection), place bottom-center with 24px margin.
pub fn compute_popover_placement(
    selection: ScreenRect,
    viewport: DisplayViewport,
    popover_width: f32,
    popover_height: f32,
) -> PopoverPlacement {
    let wa = if viewport.work_area.is_valid() {
        viewport.work_area
    } else if viewport.bounds.is_valid() {
        viewport.bounds
    } else {
        ScreenRect::new(0.0, 0.0, popover_width.max(1.0), popover_height.max(1.0))
    };

    let req_w = if popover_width.is_finite() && popover_width > 0.0 {
        popover_width
    } else {
        1.0
    };
    let req_h = if popover_height.is_finite() && popover_height > 0.0 {
        popover_height
    } else {
        1.0
    };
    let width = req_w.min(wa.width).max(1.0);
    let height = req_h.min(wa.height).max(1.0);
    let max_x = (wa.right() - width).max(wa.x);
    let max_y = (wa.bottom() - height).max(wa.y);

    if selection.is_valid() {
        let clamped_x = selection.x.clamp(wa.x, max_x);

        let below_y = selection.bottom() + POPOVER_ANCHOR_GAP_PX;
        if below_y >= wa.y && below_y + height <= wa.bottom() {
            return PopoverPlacement {
                bounds: ScreenRect::new(clamped_x, below_y, width, height),
                placed_above: false,
            };
        }

        let above_y = selection.y - POPOVER_ANCHOR_GAP_PX - height;
        if above_y >= wa.y && above_y + height <= wa.bottom() {
            return PopoverPlacement {
                bounds: ScreenRect::new(clamped_x, above_y, width, height),
                placed_above: true,
            };
        }
    }

    let center_x = (wa.x + (wa.width - width) * 0.5).clamp(wa.x, max_x);
    let fallback_y = (wa.bottom() - height - FALLBACK_BOTTOM_MARGIN_PX).clamp(wa.y, max_y);
    PopoverPlacement {
        bounds: ScreenRect::new(center_x, fallback_y, width, height),
        placed_above: false,
    }
}

/// Returns true once pointer displacement reaches or exceeds [`DRAG_THRESHOLD_PX`].
pub fn should_enter_drag_select(start_x: f32, start_y: f32, curr_x: f32, curr_y: f32) -> bool {
    if !start_x.is_finite() || !start_y.is_finite() || !curr_x.is_finite() || !curr_y.is_finite() {
        return false;
    }
    let dx = curr_x - start_x;
    let dy = curr_y - start_y;
    (dx * dx + dy * dy) >= (DRAG_THRESHOLD_PX * DRAG_THRESHOLD_PX)
}

/// Downscales `(width, height)` proportionally so `max(w, h) <= max_long_edge` without upscaling.
pub fn compute_scaled_dimensions(width: u32, height: u32, max_long_edge: u32) -> (u32, u32) {
    if width == 0 || height == 0 || max_long_edge == 0 {
        return (width, height);
    }
    let long_edge = width.max(height);
    if long_edge <= max_long_edge {
        return (width, height);
    }
    let scale = (max_long_edge as f64) / (long_edge as f64);
    let scaled_w = ((width as f64) * scale)
        .round()
        .clamp(1.0, max_long_edge as f64) as u32;
    let scaled_h = ((height as f64) * scale)
        .round()
        .clamp(1.0, max_long_edge as f64) as u32;
    (scaled_w, scaled_h)
}

/// Returns `true` when `selection` covers strictly less than 45% of `window_bounds` area,
/// signaling that a zoomed-out surrounding window crop adds useful headers/channel context.
pub fn should_include_surrounding_context(
    selection: ScreenRect,
    window_bounds: ScreenRect,
) -> bool {
    if !selection.is_valid() || !window_bounds.is_valid() {
        return false;
    }
    let win_area = window_bounds.area();
    if win_area <= f32::EPSILON {
        return false;
    }
    let clipped = selection.clamp_to(window_bounds);
    let effective_area = if clipped.is_valid() {
        clipped.area()
    } else {
        selection.area()
    };
    (effective_area / win_area) < SURROUNDING_CONTEXT_AREA_RATIO_LIMIT
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_viewport() -> DisplayViewport {
        DisplayViewport {
            display_index: 0,
            bounds: ScreenRect::new(0.0, 0.0, 1440.0, 900.0),
            work_area: ScreenRect::new(0.0, 25.0, 1440.0, 825.0),
            scale_factor: 2.0,
        }
    }

    #[test]
    fn screen_rect_primitives_and_hidpi_scaling() {
        let r = ScreenRect::from_two_points(200.0, 300.0, 100.0, 150.0);
        assert_eq!(r, ScreenRect::new(100.0, 150.0, 100.0, 150.0));
        assert_eq!(r.right(), 200.0);
        assert_eq!(r.bottom(), 300.0);
        assert_eq!(r.center(), (150.0, 225.0));
        assert_eq!(r.area(), 15_000.0);
        assert!(r.contains(150.0, 200.0));
        assert!(!r.contains(201.0, 200.0));
        assert_eq!(r.to_physical_px(2.0), [200, 300, 200, 300]);

        let frac = ScreenRect::new(10.2, 20.4, 10.2, 5.2);
        assert_eq!(frac.to_physical_px(1.5), [15, 30, 16, 9]);
    }

    #[test]
    fn pad_and_clamp_stays_within_display_bounds() {
        let display = ScreenRect::new(0.0, 0.0, 1440.0, 900.0);
        let corner = ScreenRect::new(4.0, 5.0, 100.0, 60.0);
        let padded = corner.pad_and_clamp(12.0, display);
        assert_eq!(padded, ScreenRect::new(0.0, 0.0, 116.0, 77.0));
    }

    #[test]
    fn popover_placement_below_above_and_fullscreen_fallback() {
        let vp = sample_viewport();
        let top_sel = ScreenRect::new(120.0, 80.0, 240.0, 60.0);
        let below = compute_popover_placement(top_sel, vp, 416.0, 260.0);
        assert!(!below.placed_above);
        assert_eq!(below.bounds.x, 120.0);
        assert_eq!(below.bounds.y, 148.0);

        let bottom_sel = ScreenRect::new(1200.0, 720.0, 200.0, 80.0);
        let above = compute_popover_placement(bottom_sel, vp, 416.0, 260.0);
        assert!(above.placed_above);
        assert_eq!(above.bounds.x, 1440.0 - 416.0);
        assert_eq!(above.bounds.y, 720.0 - 8.0 - 260.0);

        let full_sel = ScreenRect::new(0.0, 25.0, 1440.0, 825.0);
        let fallback = compute_popover_placement(full_sel, vp, 416.0, 300.0);
        assert!(!fallback.placed_above);
        assert_eq!(fallback.bounds.x, (1440.0 - 416.0) * 0.5);
        assert_eq!(fallback.bounds.y, 850.0 - 300.0 - 24.0);
    }

    #[test]
    fn drag_threshold_and_scaled_dimensions_and_surrounding_context() {
        assert!(!should_enter_drag_select(10.0, 10.0, 13.0, 14.0)); // dist = 5.0 < 6.0
        assert!(should_enter_drag_select(10.0, 10.0, 16.0, 10.0)); // dist = 6.0

        assert_eq!(compute_scaled_dimensions(800, 600, 1568), (800, 600));
        assert_eq!(compute_scaled_dimensions(3136, 1568, 1568), (1568, 784));
        assert_eq!(compute_scaled_dimensions(500, 2000, 1000), (250, 1000));

        let win = ScreenRect::new(0.0, 0.0, 1000.0, 1000.0);
        let small_cell = ScreenRect::new(100.0, 100.0, 300.0, 100.0); // 3%
        let half_window = ScreenRect::new(0.0, 0.0, 1000.0, 500.0); // 50%
        assert!(should_include_surrounding_context(small_cell, win));
        assert!(!should_include_surrounding_context(half_window, win));
    }
}
