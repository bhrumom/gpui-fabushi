//! Pure overlay geometry, curved Bezier arrow sampling, Catmull-Rom stroke smoothing, paced ink
//! segment scheduling, selective outline-only click-through hit-testing, and window/element anchor
//! tracking for Fabushi Guide and screen annotations.

use std::collections::HashMap;
use std::f64::consts::PI;

use serde::{Deserialize, Serialize};

use super::draw_overlay::{DrawBoard, DrawBoardItem, DrawSpec, DrawVerb};

pub const DRAW_MOVE_SETTLE_MS: u64 = 500;
pub const DRAW_MIN_OUTLINE_HIT_BAND_PT: f64 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Point2D {
    pub x: f64,
    pub y: f64,
}

impl Point2D {
    pub const fn new(x: f64, y: f64) -> Self { Self { x, y } }
    pub fn dist(self, other: Self) -> f64 { (other.x - self.x).hypot(other.y - self.y) }
    pub const fn to_array(self) -> [f64; 2] { [self.x, self.y] }
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Rect2D {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect2D {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self { Self { x, y, w, h } }
    pub const fn from_array(r: [f64; 4]) -> Self { Self::new(r[0], r[1], r[2], r[3]) }
    pub const fn to_array(self) -> [f64; 4] { [self.x, self.y, self.w, self.h] }
    pub fn mid_x(self) -> f64 { self.x + self.w * 0.5 }
    pub fn mid_y(self) -> f64 { self.y + self.h * 0.5 }
    pub fn max_x(self) -> f64 { self.x + self.w }
    pub fn max_y(self) -> f64 { self.y + self.h }
    pub fn inset(self, dx: f64, dy: f64) -> Self { Self::new(self.x + dx, self.y + dy, self.w - 2.0 * dx, self.h - 2.0 * dy) }
    pub fn offset(self, dx: f64, dy: f64) -> Self { Self::new(self.x + dx, self.y + dy, self.w, self.h) }
    pub fn contains(self, p: Point2D) -> bool {
        self.w > 0.0 && self.h > 0.0 && p.x >= self.x && p.x <= self.max_x() && p.y >= self.y && p.y <= self.max_y()
    }
    pub fn bounding(points: &[Point2D]) -> Self {
        let first = match points.first() { Some(&p) => p, None => return Self::default() };
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (first.x, first.y, first.x, first.y);
        for &p in &points[1..] {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        Self::new(min_x, min_y, max_x - min_x, max_y - min_y)
    }
}

/// Resolved placement of a [`DrawSpec`] in global display points.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrawPlacement {
    pub rect: Rect2D,
    pub points: Vec<Point2D>,
    pub anchor: Point2D,
}

impl DrawPlacement {
    pub fn offset(self, dx: f64, dy: f64) -> Self {
        Self {
            rect: self.rect.offset(dx, dy),
            points: self.points.into_iter().map(|p| Point2D::new(p.x + dx, p.y + dy)).collect(),
            anchor: Point2D::new(self.anchor.x + dx, self.anchor.y + dy),
        }
    }
}

/// Maps a [`DrawSpec`] into global display coordinates via frame scaling or `element_rect`.
pub fn place_draw_spec(
    spec: &DrawSpec,
    frame_size: (u32, u32),
    display_bounds: Rect2D,
    element_rect: Option<Rect2D>,
) -> Option<DrawPlacement> {
    if let Some(el) = element_rect {
        return place_on_element(spec, el, Some(display_bounds));
    }
    if (spec.verb == DrawVerb::Answer && spec.nums.is_empty()) || frame_size.0 == 0 || frame_size.1 == 0 {
        return None;
    }
    let (sx, sy) = (display_bounds.w / frame_size.0 as f64, display_bounds.h / frame_size.1 as f64);
    let to_g = |px: i32, py: i32| Point2D::new(display_bounds.x + (px as f64 + 0.5) * sx, display_bounds.y + (py as f64 + 0.5) * sy);
    let n = &spec.nums;
    match spec.verb {
        DrawVerb::Box | DrawVerb::Highlight | DrawVerb::Ellipse | DrawVerb::Erase if n.len() == 4 => {
            let r = Rect2D::new(display_bounds.x + n[0] as f64 * sx, display_bounds.y + n[1] as f64 * sy, n[2] as f64 * sx, n[3] as f64 * sy);
            Some(DrawPlacement { rect: r, points: Vec::new(), anchor: Point2D::new(r.mid_x(), r.max_y()) })
        }
        DrawVerb::Circle if n.len() == 3 => {
            let (c, rad) = (to_g(n[0], n[1]), n[2] as f64 * sx);
            let r = Rect2D::new(c.x - rad, c.y - rad, 2.0 * rad, 2.0 * rad);
            Some(DrawPlacement { rect: r, points: Vec::new(), anchor: Point2D::new(c.x, r.max_y()) })
        }
        DrawVerb::Line | DrawVerb::Arrow if n.len() == 4 => {
            let (a, b) = (to_g(n[0], n[1]), to_g(n[2], n[3]));
            Some(DrawPlacement { rect: Rect2D::bounding(&[a, b]), points: vec![a, b], anchor: a })
        }
        DrawVerb::Stroke if n.len() >= 4 && n.len() % 2 == 0 => {
            let pts: Vec<Point2D> = n.chunks_exact(2).map(|p| to_g(p[0], p[1])).collect();
            let rect = Rect2D::bounding(&pts);
            Some(DrawPlacement { anchor: Point2D::new(rect.mid_x(), rect.max_y()), rect, points: pts })
        }
        DrawVerb::Pen | DrawVerb::Marker => {
            let pts: Vec<Point2D> = expand_relative_ink_path(n)?.into_iter().map(|(x, y)| to_g(x, y)).collect();
            let rect = Rect2D::bounding(&pts);
            Some(DrawPlacement { anchor: Point2D::new(rect.mid_x(), rect.max_y()), rect, points: pts })
        }
        DrawVerb::Step | DrawVerb::Label | DrawVerb::Card | DrawVerb::Text | DrawVerb::Answer if n.len() == 2 => {
            let p = to_g(n[0], n[1]);
            Some(DrawPlacement { rect: Rect2D::new(p.x - 13.0, p.y - 13.0, 26.0, 26.0), points: Vec::new(), anchor: p })
        }
        _ => None,
    }
}

fn place_on_element(spec: &DrawSpec, el: Rect2D, bounds: Option<Rect2D>) -> Option<DrawPlacement> {
    let c = Point2D::new(el.mid_x(), el.mid_y());
    match spec.verb {
        DrawVerb::Box | DrawVerb::Highlight => {
            let r = el.inset(-4.0, -4.0);
            Some(DrawPlacement { rect: r, points: Vec::new(), anchor: Point2D::new(r.mid_x(), r.max_y()) })
        }
        DrawVerb::Ellipse => {
            let r = el.inset(-10.0, -8.0);
            Some(DrawPlacement { rect: r, points: Vec::new(), anchor: Point2D::new(r.mid_x(), r.max_y()) })
        }
        DrawVerb::Circle => {
            let rad = el.w.hypot(el.h) * 0.5 + 4.0;
            let r = Rect2D::new(c.x - rad, c.y - rad, 2.0 * rad, 2.0 * rad);
            Some(DrawPlacement { rect: r, points: Vec::new(), anchor: Point2D::new(c.x, r.max_y()) })
        }
        DrawVerb::Arrow => {
            let (a, b) = arrow_to_element(el, bounds, 90.0);
            Some(DrawPlacement { rect: Rect2D::bounding(&[a, b]), points: vec![a, b], anchor: a })
        }
        DrawVerb::Step => {
            let p = Point2D::new(el.x - 4.0, el.mid_y());
            Some(DrawPlacement { rect: Rect2D::new(p.x - 13.0, p.y - 13.0, 26.0, 26.0), points: Vec::new(), anchor: p })
        }
        DrawVerb::Label => Some(DrawPlacement { rect: el, points: Vec::new(), anchor: Point2D::new(el.mid_x(), el.max_y() + 6.0) }),
        DrawVerb::Card | DrawVerb::Answer => Some(DrawPlacement { rect: el, points: Vec::new(), anchor: Point2D::new(el.max_x() + 12.0, el.y) }),
        _ => None,
    }
}

/// Computes an incoming arrow `(start, tip)` from outside `el` stopping 6pt short of its edge.
pub fn arrow_to_element(el: Rect2D, bounds: Option<Rect2D>, reach: f64) -> (Point2D, Point2D) {
    let center = Point2D::new(el.mid_x(), el.mid_y());
    let mut start = Point2D::new(el.x - reach, el.y - reach * 0.6);
    for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let sx = if dx < 0.0 { el.x } else { el.max_x() } + dx * reach;
        let sy = if dy < 0.0 { el.y } else { el.max_y() } + dy * reach * 0.6;
        let cand = Point2D::new(sx, sy);
        if bounds.map_or(true, |b| b.inset(12.0, 12.0).contains(cand)) { start = cand; break; }
    }
    (start, rect_edge_point(el.inset(-6.0, -6.0), start, center))
}

fn rect_edge_point(r: Rect2D, from: Point2D, c: Point2D) -> Point2D {
    let (dx, dy) = (from.x - c.x, from.y - c.y);
    if dx == 0.0 && dy == 0.0 { return c; }
    let tx = if dx == 0.0 { f64::INFINITY } else { (r.w * 0.5) / dx.abs() };
    let ty = if dy == 0.0 { f64::INFINITY } else { (r.h * 0.5) / dy.abs() };
    let t = tx.min(ty).min(1.0);
    Point2D::new(c.x + dx * t, c.y + dy * t)
}

/// Upward-bending quadratic Bezier control point for a curved arrow (`None` if straight).
pub fn arrow_control_point(from: Point2D, to: Point2D, straight: bool) -> Option<Point2D> {
    if straight { return None; }
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let dist = dx.hypot(dy);
    if dist <= 1.0 { return None; }
    let (mut nx, mut ny) = (-dy / dist, dx / dist);
    if ny > 0.0 || (ny == 0.0 && nx > 0.0) { nx = -nx; ny = -ny; }
    let bend = (dist * 0.2).min(80.0);
    Some(Point2D::new((from.x + to.x) * 0.5 + nx * bend, (from.y + to.y) * 0.5 + ny * bend))
}

/// Samples a curved (upward quadratic Bezier) or straight arrow into `segments + 1` points.
pub fn sample_curved_arrow(from: Point2D, to: Point2D, straight: bool, segments: usize) -> Vec<Point2D> {
    let steps = segments.max(1);
    let ctrl = arrow_control_point(from, to, straight);
    (0..=steps)
        .map(|i| {
            let t = i as f64 / steps as f64;
            match ctrl {
                Some(c) => {
                    let inv = 1.0 - t;
                    Point2D::new(
                        inv * inv * from.x + 2.0 * inv * t * c.x + t * t * to.x,
                        inv * inv * from.y + 2.0 * inv * t * c.y + t * t * to.y,
                    )
                }
                None => Point2D::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t),
            }
        })
        .collect()
}

/// Computes `(tip, left_wing, right_wing)` aligned to the curve tangent at `to`.
pub fn arrowhead_triangle(from: Point2D, to: Point2D, straight: bool, head_size: f64) -> (Point2D, Point2D, Point2D) {
    let origin = arrow_control_point(from, to, straight).unwrap_or(from);
    let angle = (to.y - origin.y).atan2(to.x - origin.x);
    let spread = PI / 7.0;
    let left = Point2D::new(to.x - (angle - spread).cos() * head_size, to.y - (angle - spread).sin() * head_size);
    let right = Point2D::new(to.x - (angle + spread).cos() * head_size, to.y - (angle + spread).sin() * head_size);
    (to, left, right)
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CatmullRomSegment {
    pub start: Point2D,
    pub c1: Point2D,
    pub c2: Point2D,
    pub end: Point2D,
}

/// Converts a polyline into Catmull-Rom cubic Bezier segments passing through every vertex.
pub fn smooth_stroke_catmull_rom(points: &[Point2D]) -> Vec<CatmullRomSegment> {
    if points.len() < 2 { return Vec::new(); }
    let last = points.len() - 1;
    (0..last)
        .map(|i| {
            let (p0, p1, p2, p3) = (points[i.saturating_sub(1)], points[i], points[i + 1], points[(i + 2).min(last)]);
            CatmullRomSegment {
                start: p1,
                c1: Point2D::new(p1.x + (p2.x - p0.x) / 6.0, p1.y + (p2.y - p0.y) / 6.0),
                c2: Point2D::new(p2.x - (p3.x - p1.x) / 6.0, p2.y - (p3.y - p1.y) / 6.0),
                end: p2,
            }
        })
        .collect()
}

/// Samples Catmull-Rom cubic segments into a dense polyline for renderers or outline hit-testing.
pub fn sample_catmull_rom_polyline(points: &[Point2D], subdivisions: usize) -> Vec<Point2D> {
    let segs = smooth_stroke_catmull_rom(points);
    if segs.is_empty() { return points.to_vec(); }
    let sub = subdivisions.max(1);
    let mut out = Vec::with_capacity(segs.len() * sub + 1);
    out.push(segs[0].start);
    for s in segs {
        for step in 1..=sub {
            let t = step as f64 / sub as f64;
            let u = 1.0 - t;
            out.push(Point2D::new(
                u * u * u * s.start.x + 3.0 * u * u * t * s.c1.x + 3.0 * u * t * t * s.c2.x + t * t * t * s.end.x,
                u * u * u * s.start.y + 3.0 * u * u * t * s.c1.y + 3.0 * u * t * t * s.c2.y + t * t * t * s.end.y,
            ));
        }
    }
    out
}

/// Expands relative `pen` / `marker` coordinates `[x0, y0, dx1, dy1, ...]` into absolute points.
pub fn expand_relative_ink_path(nums: &[i32]) -> Option<Vec<(i32, i32)>> {
    if nums.len() < 4 || nums.len() % 2 != 0 { return None; }
    let (mut cx, mut cy) = (nums[0], nums[1]);
    let mut out = Vec::with_capacity(nums.len() / 2);
    out.push((cx, cy));
    for p in nums[2..].chunks_exact(2) {
        cx = cx.saturating_add(p[0]);
        cy = cy.saturating_add(p[1]);
        out.push((cx, cy));
    }
    Some(out)
}

pub fn polyline_length(points: &[Point2D]) -> f64 {
    points.windows(2).map(|w| w[0].dist(w[1])).sum()
}

pub fn polyline_point_at(points: &[Point2D], fraction: f64) -> Option<Point2D> {
    let first = *points.first()?;
    let total = polyline_length(points);
    if total <= 0.0 { return Some(first); }
    let mut rem = fraction.clamp(0.0, 1.0) * total;
    for w in points.windows(2) {
        let len = w[0].dist(w[1]);
        if rem <= len {
            let k = if len == 0.0 { 0.0 } else { rem / len };
            return Some(Point2D::new(w[0].x + (w[1].x - w[0].x) * k, w[0].y + (w[1].y - w[0].y) * k));
        }
        rem -= len;
    }
    points.last().copied()
}

/// Paced draw duration (`200..=6000 ms`) for ink/stroke paths at `speed_pt_per_s`.
pub fn ink_duration_ms(points: &[Point2D], speed_pt_per_s: f64) -> u64 {
    ((polyline_length(points) / speed_pt_per_s.max(1.0)).clamp(0.2, 6.0) * 1000.0).round() as u64
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PacedInkSegment {
    pub from: Point2D,
    pub to: Point2D,
    pub start_ms: u64,
    pub end_ms: u64,
}

/// Schedules per-segment start/end timestamps across `points` proportional to arc length.
pub fn plan_paced_ink_segments(points: &[Point2D], origin_ms: u64, speed_pt_per_s: f64) -> Vec<PacedInkSegment> {
    if points.len() < 2 { return Vec::new(); }
    let total_ms = ink_duration_ms(points, speed_pt_per_s) as f64;
    let total_len = polyline_length(points);
    let (mut acc, mut out) = (0.0, Vec::with_capacity(points.len() - 1));
    for (idx, w) in points.windows(2).enumerate() {
        let seg_len = w[0].dist(w[1]);
        let f0 = if total_len > 0.0 { acc / total_len } else { idx as f64 / (points.len() - 1) as f64 };
        acc += seg_len;
        let f1 = if total_len > 0.0 { acc / total_len } else { (idx + 1) as f64 / (points.len() - 1) as f64 };
        out.push(PacedInkSegment {
            from: w[0], to: w[1],
            start_ms: origin_ms.saturating_add((f0 * total_ms).round() as u64),
            end_ms: origin_ms.saturating_add((f1 * total_ms).round() as u64),
        });
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrawHitKind {
    Card,
    CloseButton,
    Outline,
    LabelOrBadge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrawHitResult {
    pub item_id: String,
    pub kind: DrawHitKind,
}

/// Selective click-through hit-test: full rect for cards/labels/badges, **stroked-outline-only**
/// (`max(12.0, line_width + 8.0)`) for boxes/circles/ellipses/lines/arrows/strokes so interiors
/// stay click-through to the underlying application.
pub fn hit_test_draw_item(point: Point2D, item: &DrawBoardItem, now_ms: u64) -> Option<DrawHitKind> {
    if item.opacity_at(now_ms) <= 0.3 { return None; }
    let rect = Rect2D::from_array(item.bounds);
    let lw = item.spec.options.width.map(|w| w as f64).unwrap_or(match item.spec.verb {
        DrawVerb::Marker => 16.0,
        DrawVerb::Arrow | DrawVerb::Stroke | DrawVerb::Pen => 3.5,
        _ => 3.0,
    });
    let half_band = (lw + 8.0).max(DRAW_MIN_OUTLINE_HIT_BAND_PT) * 0.5;

    match item.spec.verb {
        DrawVerb::Card | DrawVerb::Answer => rect.contains(point).then_some(DrawHitKind::Card),
        DrawVerb::Step | DrawVerb::Label | DrawVerb::Text => {
            let a = Rect2D::new(item.anchor[0] - 13.0, item.anchor[1] - 13.0, 26.0, 26.0);
            (rect.contains(point) || a.contains(point)).then_some(DrawHitKind::LabelOrBadge)
        }
        DrawVerb::Box | DrawVerb::Highlight => {
            (rect.inset(-half_band, -half_band).contains(point) && !rect.inset(half_band, half_band).contains(point))
                .then_some(DrawHitKind::Outline)
        }
        DrawVerb::Circle | DrawVerb::Ellipse if rect.w > 0.0 && rect.h > 0.0 => {
            let (rx, ry) = (rect.w * 0.5, rect.h * 0.5);
            let (dx, dy) = (point.x - rect.mid_x(), point.y - rect.mid_y());
            let out = (dx / (rx + half_band)).powi(2) + (dy / (ry + half_band)).powi(2);
            let (irx, iry) = ((rx - half_band).max(0.0), (ry - half_band).max(0.0));
            let in_hole = irx > 0.0 && iry > 0.0 && ((dx / irx).powi(2) + (dy / iry).powi(2)) < 1.0;
            (out <= 1.0 && !in_hole).then_some(DrawHitKind::Outline)
        }
        DrawVerb::Line | DrawVerb::Arrow | DrawVerb::Stroke | DrawVerb::Pen | DrawVerb::Marker => {
            let pts: Vec<Point2D> = item.points.iter().map(|&[x, y]| Point2D::new(x, y)).collect();
            let sampled = if item.spec.verb == DrawVerb::Arrow && pts.len() == 2 {
                sample_curved_arrow(pts[0], pts[1], item.spec.options.straight, 12)
            } else if matches!(item.spec.verb, DrawVerb::Stroke | DrawVerb::Pen | DrawVerb::Marker) {
                sample_catmull_rom_polyline(&pts, 6)
            } else {
                pts
            };
            sampled.windows(2).any(|w| point_to_segment_distance(point, w[0], w[1]) <= half_band).then_some(DrawHitKind::Outline)
        }
        _ => None,
    }
}

/// Topmost-first hit-test across the entire [`DrawBoard`], checking the hover close button first.
pub fn hit_test_draw_board(point: Point2D, board: &DrawBoard, hovered_item_id: Option<&str>, now_ms: u64) -> Option<DrawHitResult> {
    if let Some(hid) = hovered_item_id {
        if let Some(it) = board.items().iter().find(|i| i.item_id == hid) {
            if !it.spec.verb.is_card() {
                let close = Rect2D::new(it.bounds[0] + it.bounds[2] - 12.0, it.bounds[1] - 12.0, 24.0, 24.0);
                if close.contains(point) {
                    return Some(DrawHitResult { item_id: it.item_id.clone(), kind: DrawHitKind::CloseButton });
                }
            }
        }
    }
    for item in board.items().iter().rev() {
        if let Some(kind) = hit_test_draw_item(point, item, now_ms) {
            return Some(DrawHitResult { item_id: item.item_id.clone(), kind });
        }
    }
    None
}

fn point_to_segment_distance(p: Point2D, a: Point2D, b: Point2D) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len_sq = dx * dx + dy * dy;
    if len_sq <= f64::EPSILON { return p.dist(a); }
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / len_sq).clamp(0.0, 1.0);
    p.dist(Point2D::new(a.x + t * dx, a.y + t * dy))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DrawTrackingEvent {
    Moved { item_ids: Vec<String>, names: Vec<String> },
    Dismissed { item_ids: Vec<String>, names: Vec<String>, reason: String },
}

/// Tracks window/element movement for anchored drawings and debounces `Moved` notifications.
#[derive(Debug, Clone, Default)]
pub struct DrawAnchorTracker {
    last_moved_ms: HashMap<String, u64>,
}

impl DrawAnchorTracker {
    pub fn new() -> Self { Self::default() }

    pub fn reanchor_for_window_move(&mut self, board: &mut DrawBoard, window_id: u64, dx: f64, dy: f64, now_ms: u64) -> Vec<String> {
        if dx.abs() <= 0.5 && dy.abs() <= 0.5 { return Vec::new(); }
        let mut moved = Vec::new();
        for item in board.items_mut().iter_mut() {
            if item.window_id == Some(window_id) && !item.on_element {
                item.bounds[0] += dx;
                item.bounds[1] += dy;
                item.anchor[0] += dx;
                item.anchor[1] += dy;
                for pt in &mut item.points { pt[0] += dx; pt[1] += dy; }
                self.last_moved_ms.insert(item.item_id.clone(), now_ms);
                moved.push(item.item_id.clone());
            }
        }
        moved
    }

    pub fn reanchor_for_element_frame(
        &mut self,
        board: &mut DrawBoard,
        item_id: &str,
        new_element_rect: Option<Rect2D>,
        display_bounds: Rect2D,
        now_ms: u64,
    ) -> Option<DrawTrackingEvent> {
        let new_rect = match new_element_rect {
            Some(r) if r.w > 0.0 && r.h > 0.0 => r,
            _ => {
                self.last_moved_ms.remove(item_id);
                let removed = board.dismiss_by_id(item_id)?;
                return Some(DrawTrackingEvent::Dismissed {
                    names: removed.name().map(|n| vec![n.to_string()]).unwrap_or_default(),
                    item_ids: vec![removed.item_id],
                    reason: "element_gone".to_string(),
                });
            }
        };
        let item = board.items_mut().iter_mut().find(|it| it.item_id == item_id && it.on_element)?;
        let placed = place_draw_spec(&item.spec, (1, 1), display_bounds, Some(new_rect))?;
        let next_bounds = placed.rect.to_array();
        if (0..4).any(|i| (item.bounds[i] - next_bounds[i]).abs() > 1.0) {
            item.bounds = next_bounds;
            item.anchor = placed.anchor.to_array();
            item.points = placed.points.into_iter().map(Point2D::to_array).collect();
            self.last_moved_ms.insert(item.item_id.clone(), now_ms);
        }
        None
    }

    pub fn dismiss_closed_window(&mut self, board: &mut DrawBoard, window_id: u64) -> Option<DrawTrackingEvent> {
        let removed = board.dismiss_window(window_id);
        if removed.is_empty() { return None; }
        let (mut ids, mut names) = (Vec::with_capacity(removed.len()), Vec::new());
        for it in removed {
            self.last_moved_ms.remove(&it.item_id);
            if let Some(n) = it.name() { names.push(n.to_string()); }
            ids.push(it.item_id);
        }
        Some(DrawTrackingEvent::Dismissed { item_ids: ids, names, reason: "window_closed".to_string() })
    }

    pub fn flush_settled_moves(&mut self, board: &DrawBoard, now_ms: u64, settle_ms: u64) -> Option<DrawTrackingEvent> {
        let (mut settled, mut stale) = (Vec::new(), Vec::new());
        for (id, &when) in &self.last_moved_ms {
            if !board.items().iter().any(|it| &it.item_id == id) {
                stale.push(id.clone());
            } else if now_ms.saturating_sub(when) >= settle_ms {
                settled.push(id.clone());
            }
        }
        for k in stale.iter().chain(settled.iter()) { self.last_moved_ms.remove(k); }
        if settled.is_empty() { return None; }
        settled.sort();
        let names = settled
            .iter()
            .filter_map(|id| board.items().iter().find(|it| &it.item_id == id).and_then(|it| it.name()).map(str::to_string))
            .collect();
        Some(DrawTrackingEvent::Moved { item_ids: settled, names })
    }
}
