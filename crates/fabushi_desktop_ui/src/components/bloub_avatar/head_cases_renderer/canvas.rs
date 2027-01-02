//! Reusable `tiny-skia` 2.5D editorial ink & Ben-Day halftone drawing canvas.
//!
//! Provides a Canvas2D-ergonomic [`DrawCtx`] wrapping a `tiny_skia::Pixmap` with:
//! - Save/restore stacks for 2D affine transforms, hierarchical alpha, and nested clip masks
//! - Strictly clipped 45-degree Ben-Day halftone screen patterns (`Light`, `Medium`, `Heavy`, `White`)
//! - Warm archival linen paper backdrop (`#DDD8CE -> #C5BFB3` + deterministic weave & grain)
//! - Feathered vertical destination-out bottom fade and circular medallion AA alpha masking
//! - Thread-local scratch `Pixmap` and `Mask` pools capped at `256x256` to prevent heap churn

use std::cell::RefCell;
use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::sync::OnceLock;

use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, GradientStop, LineCap, LineJoin, LinearGradient,
    Mask, Paint, Path, PathBuilder, Pattern, Pixmap, PixmapPaint, Point, RadialGradient, Rect,
    SpreadMode, Stroke, StrokeDash, Transform,
};

const MAX_RETAINED_SIDE: u32 = 256;
const HALFTONE_TILE_PX: u32 = 24;
const PAPER_TILE_PX: u32 = 160;

/// Primary editorial India ink (`#1F1B17`).
#[inline]
pub fn ink() -> Color { Color::from_rgba8(31, 27, 23, 255) }

/// Secondary soft editorial ink (`rgba(31, 27, 23, 0.72)`).
#[inline]
pub fn ink_soft() -> Color { Color::from_rgba8(31, 27, 23, 184) }

#[inline]
pub fn rgb(r: u8, g: u8, b: u8) -> Color { Color::from_rgba8(r, g, b, 255) }

#[inline]
pub fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color::from_rgba8(r, g, b, (a.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8)
}

#[inline]
pub fn rgb_arr(c: [u8; 3]) -> Color { Color::from_rgba8(c[0], c[1], c[2], 255) }

#[inline]
fn scale_color_alpha(c: Color, factor: f32) -> Color {
    Color::from_rgba(c.red(), c.green(), c.blue(), (c.alpha() * factor).clamp(0.0, 1.0))
        .unwrap_or(Color::TRANSPARENT)
}

#[inline]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 { a + (b - a) * t }

#[inline]
pub fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let span = edge1 - edge0;
    if span.abs() <= 1e-6 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / span).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Ben-Day 45-degree halftone screen density preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HalftoneKind { Light, Medium, Heavy, White }

/// Decorative vector glyph inside optional comic speech/caption badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComicGlyph { Ellipsis, Exclaim, Question, Bars, Spark }

struct HalftoneTiles { light: Pixmap, medium: Pixmap, heavy: Pixmap, white: Pixmap }

fn build_halftone_tile(dot_radius_px: f32, color: Color) -> Pixmap {
    let mut pm = Pixmap::new(HALFTONE_TILE_PX, HALFTONE_TILE_PX).expect("halftone tile size");
    let mut pb = PathBuilder::new();
    let (q1, q3) = ((HALFTONE_TILE_PX as f32) * 0.25, (HALFTONE_TILE_PX as f32) * 0.75);
    pb.push_circle(q1, q1, dot_radius_px);
    pb.push_circle(q3, q3, dot_radius_px);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
    pm
}

fn halftone_tiles() -> &'static HalftoneTiles {
    static TILES: OnceLock<HalftoneTiles> = OnceLock::new();
    TILES.get_or_init(|| HalftoneTiles {
        light: build_halftone_tile(2.15, rgba(26, 22, 18, 0.14)),
        medium: build_halftone_tile(3.15, rgba(26, 22, 18, 0.31)),
        heavy: build_halftone_tile(4.15, rgba(26, 22, 18, 0.46)),
        white: build_halftone_tile(2.65, rgba(248, 244, 236, 0.23)),
    })
}

fn paper_grain_tile() -> &'static Pixmap {
    static TILE: OnceLock<Pixmap> = OnceLock::new();
    TILE.get_or_init(|| {
        let mut pm = Pixmap::new(PAPER_TILE_PX, PAPER_TILE_PX).expect("paper tile size");
        let w = PAPER_TILE_PX as f32;
        let mut weave_paint = Paint::default();
        weave_paint.set_color(rgba(68, 59, 48, 0.036));
        weave_paint.anti_alias = false;
        let stroke = Stroke { width: 1.0, ..Stroke::default() };
        let mut pb = PathBuilder::new();
        for i in (0..PAPER_TILE_PX).step_by(3) {
            let pos = (i as f32) + 0.5;
            pb.move_to(0.0, pos);
            pb.line_to(w, pos);
            pb.move_to(pos, 0.0);
            pb.line_to(pos, w);
        }
        if let Some(path) = pb.finish() {
            pm.stroke_path(&path, &weave_paint, &stroke, Transform::identity(), None);
        }
        // Deterministic Park-Miller LCG matching fabushi_head_cases_v2.html seed 4219.
        let mut seed: u64 = 4219;
        let mut rnd = || -> f32 {
            seed = (seed * 16807) % 2_147_483_647;
            ((seed - 1) as f32) / 2_147_483_646.0
        };
        let mut speck_paint = Paint::default();
        speck_paint.anti_alias = false;
        for _ in 0..2100 {
            let (x, y) = ((rnd() * w).floor(), (rnd() * w).floor());
            let dark = rnd() > 0.46;
            let a = if dark { 0.018 + rnd() * 0.044 } else { 0.025 + rnd() * 0.048 };
            speck_paint.set_color(if dark { rgba(52, 44, 36, a) } else { rgba(255, 252, 244, a) });
            if let Some(r) = Rect::from_xywh(x, y, 1.0, 1.0) {
                pm.fill_rect(r, &speck_paint, Transform::identity(), None);
            }
        }
        pm
    })
}

/// Appends an elliptical arc from `start_rad` to `end_rad` (clockwise in Y-down coordinates).
#[allow(clippy::too_many_arguments)]
pub fn push_arc(
    pb: &mut PathBuilder, cx: f32, cy: f32, rx: f32, ry: f32,
    rot_rad: f32, start_rad: f32, end_rad: f32, move_first: bool,
) {
    let (rx, ry, sweep) = (rx.abs(), ry.abs(), end_rad - start_rad);
    if rx <= 1e-4 || ry <= 1e-4 || sweep.abs() <= 1e-5 {
        return;
    }
    let (sin_r, cos_r) = rot_rad.sin_cos();
    let xform = |lx: f32, ly: f32| (cx + lx * cos_r - ly * sin_r, cy + lx * sin_r + ly * cos_r);
    let segs = ((sweep.abs() / FRAC_PI_2).ceil() as usize).clamp(1, 8);
    let step = sweep / (segs as f32);
    let k = (4.0 / 3.0) * (step * 0.25).tan();
    let (s0, c0) = start_rad.sin_cos();
    let (p0x, p0y) = xform(rx * c0, ry * s0);
    if move_first { pb.move_to(p0x, p0y); } else { pb.line_to(p0x, p0y); }
    let mut a0 = start_rad;
    for _ in 0..segs {
        let a1 = a0 + step;
        let ((sa0, ca0), (sa1, ca1)) = (a0.sin_cos(), a1.sin_cos());
        let (c1x, c1y) = xform(rx * (ca0 - k * sa0), ry * (sa0 + k * ca0));
        let (c2x, c2y) = xform(rx * (ca1 + k * sa1), ry * (sa1 - k * ca1));
        let (ex, ey) = xform(rx * ca1, ry * sa1);
        pb.cubic_to(c1x, c1y, c2x, c2y, ex, ey);
        a0 = a1;
    }
}

pub fn circle_path(cx: f32, cy: f32, r: f32) -> Option<Path> {
    if r <= 1e-4 || !r.is_finite() { None } else { PathBuilder::from_circle(cx, cy, r) }
}

pub fn ellipse_path(cx: f32, cy: f32, rx: f32, ry: f32, rot_rad: f32) -> Option<Path> {
    if rx <= 1e-4 || ry <= 1e-4 || !rx.is_finite() || !ry.is_finite() {
        return None;
    }
    if rot_rad.abs() <= 1e-4 {
        return Rect::from_xywh(cx - rx, cy - ry, rx * 2.0, ry * 2.0).and_then(PathBuilder::from_oval);
    }
    let mut pb = PathBuilder::new();
    push_arc(&mut pb, cx, cy, rx, ry, rot_rad, 0.0, TAU, true);
    pb.close();
    pb.finish()
}

pub fn arc_path(
    cx: f32, cy: f32, rx: f32, ry: f32, rot_rad: f32, start_rad: f32, end_rad: f32,
) -> Option<Path> {
    let mut pb = PathBuilder::new();
    push_arc(&mut pb, cx, cy, rx, ry, rot_rad, start_rad, end_rad, true);
    pb.finish()
}

pub fn round_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<Path> {
    if w <= 1e-4 || h <= 1e-4 { return None; }
    let r = radius.clamp(0.0, (w * 0.5).min(h * 0.5));
    if r <= 1e-4 { return rect_path(x, y, w, h); }
    let (k, x1, y1) = (r * 0.552_284_8, x + w, y + h);
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x1 - r, y);
    pb.cubic_to(x1 - r + k, y, x1, y + r - k, x1, y + r);
    pb.line_to(x1, y1 - r);
    pb.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    pb.line_to(x + r, y1);
    pb.cubic_to(x + r - k, y1, x, y1 - r + k, x, y1 - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

pub fn rect_path(x: f32, y: f32, w: f32, h: f32) -> Option<Path> {
    Rect::from_xywh(x, y, w, h).map(PathBuilder::from_rect)
}

#[derive(Clone, Copy)]
struct CtxState { transform: Transform, alpha: f32, clip_len: usize }

/// Stateful 2D vector & Ben-Day halftone drawing context wrapping a `tiny_skia::Pixmap`.
pub struct DrawCtx<'a> {
    pixmap: &'a mut Pixmap,
    transform: Transform,
    alpha: f32,
    state_stack: Vec<CtxState>,
    active_clips: Vec<Mask>,
    spare_masks: &'a mut Vec<Mask>,
}

impl<'a> DrawCtx<'a> {
    pub fn new(pixmap: &'a mut Pixmap, spare_masks: &'a mut Vec<Mask>) -> Self {
        Self {
            pixmap, transform: Transform::identity(), alpha: 1.0,
            state_stack: Vec::with_capacity(16), active_clips: Vec::with_capacity(4), spare_masks,
        }
    }

    #[inline]
    pub fn width(&self) -> f32 { self.pixmap.width() as f32 }

    #[inline]
    pub fn height(&self) -> f32 { self.pixmap.height() as f32 }

    pub fn save(&mut self) {
        self.state_stack.push(CtxState {
            transform: self.transform, alpha: self.alpha, clip_len: self.active_clips.len(),
        });
    }

    pub fn restore(&mut self) {
        if let Some(st) = self.state_stack.pop() {
            self.transform = st.transform;
            self.alpha = st.alpha;
            while self.active_clips.len() > st.clip_len {
                if let Some(m) = self.active_clips.pop() { self.spare_masks.push(m); }
            }
        }
    }

    #[inline]
    pub fn translate(&mut self, tx: f32, ty: f32) { self.transform = self.transform.pre_translate(tx, ty); }

    #[inline]
    pub fn rotate(&mut self, angle_rad: f32) {
        self.transform = self.transform.pre_concat(Transform::from_rotate(angle_rad.to_degrees()));
    }

    #[inline]
    pub fn scale(&mut self, sx: f32, sy: f32) { self.transform = self.transform.pre_scale(sx, sy); }

    #[inline]
    pub fn mul_alpha(&mut self, factor: f32) { self.alpha = (self.alpha * factor).clamp(0.0, 1.0); }

    /// Intersects the active clip region with `path` under the current transform.
    pub fn clip_path(&mut self, path: &Path, fill_rule: FillRule) {
        let (w, h) = (self.pixmap.width(), self.pixmap.height());
        let mut mask = loop {
            match self.spare_masks.pop() {
                Some(m) if m.width() == w && m.height() == h => break m,
                Some(_) => continue,
                None => match Mask::new(w, h) { Some(m) => break m, None => return },
            }
        };
        if let Some(prev) = self.active_clips.last() {
            mask.data_mut().copy_from_slice(prev.data());
            mask.intersect_path(path, fill_rule, true, self.transform);
        } else {
            mask.data_mut().fill(0);
            mask.fill_path(path, fill_rule, true, self.transform);
        }
        self.active_clips.push(mask);
    }

    /// Fills the current clip region with a strictly clipped 45-degree Ben-Day halftone pattern.
    pub fn fill_halftone_clipped(&mut self, kind: HalftoneKind, extra_alpha: f32) {
        let eff_alpha = (self.alpha * extra_alpha).clamp(0.0, 1.0);
        if eff_alpha <= 1e-4 { return; }
        let tiles = halftone_tiles();
        let (tile, base_spacing) = match kind {
            HalftoneKind::Light => (&tiles.light, 2.7_f32),
            HalftoneKind::Medium => (&tiles.medium, 2.5_f32),
            HalftoneKind::Heavy => (&tiles.heavy, 2.3_f32),
            HalftoneKind::White => (&tiles.white, 2.7_f32),
        };
        let sz = self.pixmap.width().min(self.pixmap.height()) as f32;
        let pat_scale = (base_spacing * 2.0 * (sz / 128.0).clamp(0.70, 2.0)) / (HALFTONE_TILE_PX as f32);
        let mut paint = Paint::default();
        paint.shader = Pattern::new(
            tile.as_ref(), SpreadMode::Repeat, FilterQuality::Bilinear, eff_alpha,
            Transform::from_scale(pat_scale, pat_scale),
        );
        paint.anti_alias = true;
        if let Some(rect) = Rect::from_xywh(0.0, 0.0, self.width(), self.height()) {
            self.pixmap.fill_rect(rect, &paint, Transform::identity(), self.active_clips.last());
        }
    }

    /// Clips strictly to `path`, applies a 45-degree Ben-Day halftone screen, and restores clip.
    pub fn apply_halftone_clipped(&mut self, path: &Path, fill_rule: FillRule, kind: HalftoneKind, extra_alpha: f32) {
        self.save();
        self.clip_path(path, fill_rule);
        self.fill_halftone_clipped(kind, extra_alpha);
        self.restore();
    }

    pub fn fill_path(&mut self, path: &Path, color: Color) {
        let c = scale_color_alpha(color, self.alpha);
        if c.alpha() <= 1e-4 { return; }
        let mut paint = Paint::default();
        paint.set_color(c);
        paint.anti_alias = true;
        self.pixmap.fill_path(path, &paint, FillRule::Winding, self.transform, self.active_clips.last());
    }

    pub fn stroke_path(&mut self, path: &Path, width: f32, color: Color) {
        self.stroke_path_inner(path, width, color, None);
    }

    pub fn stroke_path_dashed(&mut self, path: &Path, width: f32, color: Color, dash: &[f32]) {
        self.stroke_path_inner(path, width, color, StrokeDash::new(dash.to_vec(), 0.0));
    }

    fn stroke_path_inner(&mut self, path: &Path, width: f32, color: Color, dash: Option<StrokeDash>) {
        let c = scale_color_alpha(color, self.alpha);
        if width <= 1e-4 || c.alpha() <= 1e-4 { return; }
        let mut paint = Paint::default();
        paint.set_color(c);
        paint.anti_alias = true;
        let stroke = Stroke {
            width, miter_limit: 4.0, line_cap: LineCap::Round, line_join: LineJoin::Round, dash,
        };
        self.pixmap.stroke_path(path, &paint, &stroke, self.transform, self.active_clips.last());
    }

    pub fn stroke_and_fill(&mut self, path: &Path, fill: Option<Color>, stroke_width: f32, stroke_color: Color) {
        if let Some(c) = fill { self.fill_path(path, c); }
        if stroke_width > 1e-4 { self.stroke_path(path, stroke_width, stroke_color); }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: Color) {
        if let Some(p) = circle_path(cx, cy, r) { self.fill_path(&p, color); }
    }

    pub fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, width: f32, color: Color) {
        if let Some(p) = circle_path(cx, cy, r) { self.stroke_path(&p, width, color); }
    }

    pub fn stroke_and_fill_circle(
        &mut self, cx: f32, cy: f32, r: f32, fill: Option<Color>, stroke_width: f32, stroke_color: Color,
    ) {
        if let Some(p) = circle_path(cx, cy, r) { self.stroke_and_fill(&p, fill, stroke_width, stroke_color); }
    }

    pub fn fill_ellipse(&mut self, cx: f32, cy: f32, rx: f32, ry: f32, rot_rad: f32, color: Color) {
        if let Some(p) = ellipse_path(cx, cy, rx, ry, rot_rad) { self.fill_path(&p, color); }
    }

    pub fn stroke_ellipse(&mut self, cx: f32, cy: f32, rx: f32, ry: f32, rot_rad: f32, width: f32, color: Color) {
        if let Some(p) = ellipse_path(cx, cy, rx, ry, rot_rad) { self.stroke_path(&p, width, color); }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_and_fill_ellipse(
        &mut self, cx: f32, cy: f32, rx: f32, ry: f32, rot_rad: f32,
        fill: Option<Color>, stroke_width: f32, stroke_color: Color,
    ) {
        if let Some(p) = ellipse_path(cx, cy, rx, ry, rot_rad) {
            self.stroke_and_fill(&p, fill, stroke_width, stroke_color);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_arc(
        &mut self, cx: f32, cy: f32, rx: f32, ry: f32, rot_rad: f32,
        start_rad: f32, end_rad: f32, width: f32, color: Color,
    ) {
        if let Some(p) = arc_path(cx, cy, rx, ry, rot_rad, start_rad, end_rad) {
            self.stroke_path(&p, width, color);
        }
    }

    pub fn stroke_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: Color) {
        let mut pb = PathBuilder::new();
        pb.move_to(x0, y0);
        pb.line_to(x1, y1);
        if let Some(p) = pb.finish() { self.stroke_path(&p, width, color); }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_quad(&mut self, x0: f32, y0: f32, cx: f32, cy: f32, x1: f32, y1: f32, width: f32, color: Color) {
        let mut pb = PathBuilder::new();
        pb.move_to(x0, y0);
        pb.quad_to(cx, cy, x1, y1);
        if let Some(p) = pb.finish() { self.stroke_path(&p, width, color); }
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color) {
        if let Some(p) = rect_path(x, y, w, h) { self.fill_path(&p, color); }
    }

    pub fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32, width: f32, color: Color) {
        if let Some(p) = rect_path(x, y, w, h) { self.stroke_path(&p, width, color); }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_and_fill_round_rect(
        &mut self, x: f32, y: f32, w: f32, h: f32, radius: f32,
        fill: Option<Color>, stroke_width: f32, stroke_color: Color,
    ) {
        if let Some(p) = round_rect_path(x, y, w, h, radius) {
            self.stroke_and_fill(&p, fill, stroke_width, stroke_color);
        }
    }

    pub fn fill_radial_glow(&mut self, cx: f32, cy: f32, radius: f32, stops: &[(f32, Color)]) {
        if radius <= 1e-4 || self.alpha <= 1e-4 || stops.is_empty() { return; }
        let Some(path) = circle_path(cx, cy, radius) else { return; };
        let g_stops: Vec<GradientStop> = stops
            .iter()
            .map(|&(pos, col)| GradientStop::new(pos, scale_color_alpha(col, self.alpha)))
            .collect();
        let center = Point::from_xy(cx, cy);
        if let Some(shader) =
            RadialGradient::new(center, center, radius, g_stops, SpreadMode::Pad, Transform::identity())
        {
            let mut paint = Paint::default();
            paint.shader = shader;
            paint.anti_alias = true;
            self.pixmap.fill_path(&path, &paint, FillRule::Winding, self.transform, self.active_clips.last());
        }
    }

    pub fn fill_linear_gradient_path(
        &mut self, path: &Path, x0: f32, y0: f32, x1: f32, y1: f32, stops: &[(f32, Color)],
    ) {
        if self.alpha <= 1e-4 || stops.is_empty() { return; }
        let g_stops: Vec<GradientStop> = stops
            .iter()
            .map(|&(pos, col)| GradientStop::new(pos, scale_color_alpha(col, self.alpha)))
            .collect();
        if let Some(shader) = LinearGradient::new(
            Point::from_xy(x0, y0), Point::from_xy(x1, y1), g_stops, SpreadMode::Pad, Transform::identity(),
        ) {
            let mut paint = Paint::default();
            paint.shader = shader;
            paint.anti_alias = true;
            self.pixmap.fill_path(path, &paint, FillRule::Winding, self.transform, self.active_clips.last());
        }
    }

    /// Paints the warm archival linen paper backdrop (`#DDD8CE -> #C5BFB3` radial + weave grain).
    pub fn paint_archival_paper_backdrop(&mut self) {
        let (w, h) = (self.width(), self.height());
        let Some(full_rect) = Rect::from_xywh(0.0, 0.0, w, h) else { return; };
        let stops = vec![
            GradientStop::new(0.0, rgb(221, 216, 206)),
            GradientStop::new(1.0, rgb(197, 191, 179)),
        ];
        if let Some(shader) = RadialGradient::new(
            Point::from_xy(w * 0.42, h * 0.35), Point::from_xy(w * 0.50, h * 0.50),
            (w * 0.65).max(1.0), stops, SpreadMode::Pad, Transform::identity(),
        ) {
            let mut paint = Paint::default();
            paint.shader = shader;
            self.pixmap.fill_rect(full_rect, &paint, Transform::identity(), None);
        }
        let grain = paper_grain_tile();
        let mut grain_paint = Paint::default();
        grain_paint.shader = Pattern::new(
            grain.as_ref(), SpreadMode::Repeat, FilterQuality::Nearest, 0.90, Transform::identity(),
        );
        self.pixmap.fill_rect(full_rect, &grain_paint, Transform::identity(), None);
    }

    /// Applies the soft feathered vertical `DestinationOut` bottom fade in device pixel Y coords.
    pub fn apply_soft_bottom_fade(&mut self, fade_start_y: f32, fade_end_y: f32) {
        let (w, h) = (self.width(), self.height());
        let y0 = fade_start_y.clamp(0.0, h);
        let y1 = fade_end_y.clamp(y0 + 1.0, h + 1.0);
        if y0 >= h { return; }
        let stops = vec![
            GradientStop::new(0.0, rgba(0, 0, 0, 0.0)),
            GradientStop::new(0.68, rgba(0, 0, 0, 0.85)),
            GradientStop::new(1.0, rgba(0, 0, 0, 1.0)),
        ];
        if let Some(shader) = LinearGradient::new(
            Point::from_xy(0.0, y0), Point::from_xy(0.0, y1), stops, SpreadMode::Pad, Transform::identity(),
        ) {
            let mut paint = Paint::default();
            paint.shader = shader;
            paint.blend_mode = BlendMode::DestinationOut;
            if let Some(rect) = Rect::from_xywh(0.0, y0, w, (h - y0).max(0.0)) {
                self.pixmap.fill_rect(rect, &paint, Transform::identity(), None);
            }
        }
    }

    /// Draws an editorial comic bubble or yellow caption box with crisp vector ink marks.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_comic_badge_dot(
        &mut self, bx: f32, by: f32, r: f32, lw: f32, alpha: f32, is_caption_box: bool, glyph: ComicGlyph,
    ) {
        if alpha <= 0.02 { return; }
        self.save();
        self.mul_alpha(alpha);
        let (w, h) = (r * if is_caption_box { 1.18 } else { 1.02 }, r * 0.44);
        let (x, y) = (bx - w * 0.5, by - h * 0.5);
        if is_caption_box {
            if let Some(p) = rect_path(x, y, w, h) {
                self.stroke_and_fill(&p, Some(rgb(242, 207, 78)), lw * 0.95, ink());
            }
        } else {
            self.stroke_and_fill_round_rect(x, y, w, h, r * 0.14, Some(rgb(250, 247, 240)), lw * 0.92, ink());
            let mut tail = PathBuilder::new();
            tail.move_to(bx - r * 0.10, y + h);
            tail.line_to(bx - r * 0.03, y + h + r * 0.15);
            tail.line_to(bx + r * 0.12, y + h);
            if let Some(tp) = tail.finish() {
                self.stroke_and_fill(&tp, Some(rgb(250, 247, 240)), lw * 0.85, ink());
            }
        }
        match glyph {
            ComicGlyph::Ellipsis => for i in -1..=1 {
                self.fill_circle(bx + (i as f32) * r * 0.18, by, r * 0.048, ink());
            },
            ComicGlyph::Exclaim => {
                self.stroke_line(bx, by - h * 0.28, bx, by + h * 0.08, lw * 1.1, ink());
                self.fill_circle(bx, by + h * 0.25, r * 0.042, ink());
            }
            ComicGlyph::Question => {
                self.stroke_arc(bx, by - h * 0.10, r * 0.10, r * 0.10, 0.0, PI, TAU + 0.5, lw, ink());
                self.fill_circle(bx, by + h * 0.25, r * 0.040, ink());
            }
            ComicGlyph::Bars => {
                self.stroke_line(bx - w * 0.30, by - h * 0.12, bx + w * 0.30, by - h * 0.12, lw * 0.9, ink());
                self.stroke_line(bx - w * 0.22, by + h * 0.14, bx + w * 0.18, by + h * 0.14, lw * 0.8, ink());
            }
            ComicGlyph::Spark => {
                let s = r * 0.14;
                self.stroke_line(bx - s, by, bx + s, by, lw * 0.9, ink());
                self.stroke_line(bx, by - s, bx, by + s, lw * 0.9, ink());
            }
        }
        self.restore();
    }

    pub fn draw_thinking_dots(&mut self, r: f32, time: f32) {
        for i in 0..3 {
            let pulse = 0.45 + 0.55 * (time * 5.2 - (i as f32) * 0.9).sin();
            self.fill_circle(
                r * (0.48 + (i as f32) * 0.22),
                -r * (1.10 + pulse * 0.08),
                r * 0.075,
                rgba(31, 27, 23, 0.35 + 0.65 * pulse),
            );
        }
    }

    pub fn draw_asleep_z(&mut self, r: f32, time: f32, lw: f32) {
        let z_off = (time * 0.65).rem_euclid(1.0);
        let (zx, zy, s) = (r * (0.56 + z_off * 0.24), -r * (0.86 + z_off * 0.48), r * 0.14);
        let mut pb = PathBuilder::new();
        pb.move_to(zx - s, zy - s);
        pb.line_to(zx + s, zy - s);
        pb.line_to(zx - s, zy + s);
        pb.line_to(zx + s, zy + s);
        if let Some(p) = pb.finish() {
            self.stroke_path(&p, lw * 1.15, rgba(31, 27, 23, (1.0 - z_off) * 0.78));
        }
    }

    pub fn draw_waiting_badge_dot(&mut self, r: f32, time: f32, lw: f32) {
        let pulse = 1.0 + (time * 5.0).sin() * 0.14;
        self.stroke_and_fill_circle(
            r * 0.78, -r * 0.84, r * 0.19 * pulse,
            Some(rgb(46, 149, 232)), lw * 0.9, rgb(250, 247, 240),
        );
    }

    pub fn blit_pixmap_identity(&mut self, src: &Pixmap) {
        let paint = PixmapPaint {
            opacity: self.alpha, blend_mode: BlendMode::SourceOver, quality: FilterQuality::Nearest,
        };
        self.pixmap.draw_pixmap(0, 0, src.as_ref(), &paint, Transform::identity(), self.active_clips.last());
    }
}

impl Drop for DrawCtx<'_> {
    fn drop(&mut self) {
        while let Some(m) = self.active_clips.pop() { self.spare_masks.push(m); }
    }
}

struct ScratchPool { canvas: Option<Pixmap>, bust: Option<Pixmap>, spare_masks: Vec<Mask> }

impl ScratchPool {
    const fn new() -> Self { Self { canvas: None, bust: None, spare_masks: Vec::new() } }

    fn acquire_pair(&mut self, sz: u32) -> Option<(&mut Pixmap, &mut Pixmap, &mut Vec<Mask>)> {
        let ensure = |slot: &mut Option<Pixmap>| -> bool {
            if !slot.as_ref().is_some_and(|p| p.width() == sz && p.height() == sz) {
                *slot = Pixmap::new(sz, sz);
            }
            slot.as_mut().map(|p| { p.fill(Color::TRANSPARENT); }).is_some()
        };
        if !ensure(&mut self.canvas) || !ensure(&mut self.bust) { return None; }
        self.spare_masks.retain(|m| m.width() == sz && m.height() == sz);
        Some((self.canvas.as_mut()?, self.bust.as_mut()?, &mut self.spare_masks))
    }

    fn trim_if_oversized(&mut self) {
        if self.canvas.as_ref().is_some_and(|p| p.width() > MAX_RETAINED_SIDE || p.height() > MAX_RETAINED_SIDE) {
            self.canvas = None;
            self.bust = None;
            self.spare_masks.clear();
        } else if self.spare_masks.len() > 6 {
            self.spare_masks.truncate(6);
        }
    }
}

thread_local! {
    static SCRATCH_POOL: RefCell<ScratchPool> = const { RefCell::new(ScratchPool::new()) };
}

pub fn with_scratch_pixmaps<R>(
    sz: u32, f: impl FnOnce(&mut Pixmap, &mut Pixmap, &mut Vec<Mask>) -> R,
) -> Option<R> {
    SCRATCH_POOL.with(|cell| {
        let mut pool = cell.borrow_mut();
        let out = {
            let (canvas, bust, masks) = pool.acquire_pair(sz)?;
            Some(f(canvas, bust, masks))
        };
        pool.trim_if_oversized();
        out
    })
}

/// Converts premultiplied `Pixmap` to straight `RgbaImage`, applying circular medallion mask & rim.
pub fn pixmap_to_rgba_image(pixmap: &mut Pixmap, round_medallion: bool) -> image::RgbaImage {
    let (w, h) = (pixmap.width(), pixmap.height());
    let (sz_f, half) = (w.min(h) as f32, (w.min(h) as f32) * 0.5);
    let r_clip = half - 0.5;

    if round_medallion && sz_f >= 12.0 {
        let rim_w = (sz_f * 0.022).clamp(1.2, 2.8);
        if let Some(ring_path) = circle_path(half, half, (r_clip - rim_w * 0.52).max(1.0)) {
            let mut paint = Paint::default();
            paint.set_color(rgba(31, 27, 23, 0.22));
            paint.anti_alias = true;
            pixmap.stroke_path(&ring_path, &paint, &Stroke { width: rim_w, ..Stroke::default() }, Transform::identity(), None);
        }
        if let Some(hi_path) = circle_path(half, half, (r_clip - rim_w * 1.15).max(1.0)) {
            let mut paint = Paint::default();
            paint.set_color(rgba(255, 250, 240, 0.24));
            paint.anti_alias = true;
            pixmap.stroke_path(&hi_path, &paint, &Stroke { width: (rim_w * 0.55).max(0.8), ..Stroke::default() }, Transform::identity(), None);
        }
    }

    let mut out = image::RgbaImage::new(w, h);
    let (src, dst): (&[u8], &mut [u8]) = (pixmap.data(), out.as_mut());
    for py in 0..h {
        let (dy, row_off) = ((py as f32 + 0.5) - half, (py as usize) * (w as usize) * 4);
        for px in 0..w {
            let cov = if round_medallion {
                (r_clip + 0.5 - ((px as f32 + 0.5) - half).hypot(dy)).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let idx = row_off + (px as usize) * 4;
            let a = src[idx + 3];
            if cov <= 1e-4 || a == 0 {
                dst[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let (a_u32, half_a) = (u32::from(a), u32::from(a) >> 1);
            dst[idx] = ((u32::from(src[idx]) * 255 + half_a) / a_u32).min(255) as u8;
            dst[idx + 1] = ((u32::from(src[idx + 1]) * 255 + half_a) / a_u32).min(255) as u8;
            dst[idx + 2] = ((u32::from(src[idx + 2]) * 255 + half_a) / a_u32).min(255) as u8;
            dst[idx + 3] = ((f32::from(a) * cov) + 0.5).floor().clamp(0.0, 255.0) as u8;
        }
    }
    out
}
