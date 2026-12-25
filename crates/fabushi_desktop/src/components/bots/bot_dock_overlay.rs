//! Pure-Rust geometry, visibility policy, live-avatar capture, and BGRA8 bitmap helpers for the
//! fullscreen floating Bot dock overlay (`MinimizedIcon`).
//!
//! On macOS, embedded native `WKWebView` tabs (Mini Apps and Built-in WebKit Browser tabs) are
//! AppKit child `NSView`s composited above GPUI's `CAMetalLayer`. Without a topmost sibling overlay
//! `NSView`, the bottom-right bot avatar in fullscreen mode is visually hidden behind the live
//! `WKWebView` and cannot receive clicks or hover reactions.
//!
//! This module provides all platform-independent state, coordinate conversion, hit-testing, and
//! pixel compositing logic so it is compiled and unit-tested on every platform, while
//! [`super::macos_bot_dock_overlay`] wraps only the thin macOS AppKit `NSView` bridge.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock};

use fabushi_ui_specs::avatar::{
    CandyColorId, CandyFinish, PrismColorId, PrismFinish, PrismMotionInput, PrismShapeId,
};
use fabushi_ui_specs::contracts::avatar::{AvatarHue, AvatarMood};
use gpui::{Bounds, Pixels, RenderImage};
use parking_lot::Mutex;

use crate::components::bloub_avatar::bot_engine::BloubFrameSample;
use crate::components::bloub_avatar::plush_felt::rgba_to_gpui_render_image;
use crate::components::bloub_avatar::prism_renderer::{composite_candy_live, composite_prism_live};
use crate::components::bloub_avatar::silhouettes::{RAYON, VIEW_BOX, radius_at_angle};
use crate::views::app_shell::shell_bot_fusion::FullViewBotDockMode;
use crate::views::app_shell::webview_occlusion::WindowRectPx;

/// Extra transparent padding (logical px) around the native overlay `NSView` so plush optical
/// overflow (`128% * 1.15`), working dots, and pill drop shadows never clip against view edges.
pub const BOT_DOCK_OVERLAY_PAD_PX: f32 = 14.0;

/// Prefix shared by the fullscreen minimized bot dock live avatar instance key.
pub const FULLVIEW_DOCK_AVATAR_PREFIX: &str = "fullview-dock-fab-bot:";

/// Snapshot of the latest painted frame for the fullscreen floating bot dock avatar.
#[derive(Clone)]
pub struct CapturedDockAvatarFrame {
    pub instance_key: String,
    pub image_id: u64,
    pub image: Arc<RenderImage>,
    /// Logical offset inside the `base_size x base_size` avatar container.
    pub offset_x: f32,
    pub offset_y: f32,
    /// Logical draw width and height of the avatar sprite.
    pub draw_size: f32,
    pub base_size: f32,
    /// When true, apply an anti-aliased circular clip when converting for native AppKit display.
    pub clip_circle: bool,
}

static LATEST_DOCK_AVATAR_FRAME: OnceLock<Mutex<Option<CapturedDockAvatarFrame>>> = OnceLock::new();

fn dock_avatar_slot() -> &'static Mutex<Option<CapturedDockAvatarFrame>> {
    LATEST_DOCK_AVATAR_FRAME.get_or_init(|| Mutex::new(None))
}

/// Publishes the freshly painted live avatar frame for the fullscreen bottom-right bot dock.
///
/// Returns the previously stored `RenderImage` when replaced with a different image handle so the
/// caller can pass it to `defer_drop_exclusive_images` and prevent GPU sprite-atlas leaks.
pub fn publish_dock_avatar_frame(frame: CapturedDockAvatarFrame) -> Option<Arc<RenderImage>> {
    let mut slot = dock_avatar_slot().lock();
    let new_img_id = frame.image.id;
    let prev = slot.replace(frame);
    prev.and_then(|old| {
        if old.image.id != new_img_id {
            Some(old.image)
        } else {
            None
        }
    })
}

/// Returns the latest painted live avatar frame matching `instance_key`, if available.
pub fn latest_dock_avatar_frame(instance_key: &str) -> Option<CapturedDockAvatarFrame> {
    let guard = dock_avatar_slot().lock();
    guard
        .as_ref()
        .filter(|f| f.instance_key == instance_key)
        .cloned()
}

/// Clears the cached dock avatar frame and returns its `Arc<RenderImage>` so the caller can drop
/// its GPU sprite-atlas slot promptly when hidden.
pub fn clear_dock_avatar_frame() -> Option<Arc<RenderImage>> {
    dock_avatar_slot().lock().take().map(|old| old.image)
}

/// Inputs governing whether the native macOS fullscreen bot dock overlay should be shown above a
/// live `WKWebView` tab instead of relying solely on GPUI's `CAMetalLayer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BotDockOverlayVisibilityInput {
    pub is_macos_live: bool,
    pub is_authenticated: bool,
    pub in_chats_panel: bool,
    pub side_panel_open: bool,
    pub maximized: bool,
    pub full_view_showing_bot: bool,
    pub dock_mode: FullViewBotDockMode,
    pub active_surface_is_live_wkwebview: bool,
    pub occluded_by_shell: bool,
}

/// Pure policy deciding whether the native floating bot avatar overlay must sit above a live
/// macOS `WKWebView` tab.
pub fn should_show_native_bot_dock_overlay(input: BotDockOverlayVisibilityInput) -> bool {
    input.is_macos_live
        && input.is_authenticated
        && input.in_chats_panel
        && input.side_panel_open
        && input.maximized
        && !input.full_view_showing_bot
        && input.dock_mode == FullViewBotDockMode::MinimizedIcon
        && input.active_surface_is_live_wkwebview
        && !input.occluded_by_shell
}

/// Local rectangle inside an AppKit `NSView` (`isFlipped == NO`, bottom-left origin).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalRectPx {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl LocalRectPx {
    pub fn from_xywh(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width: width.max(0.0),
            height: height.max(0.0),
        }
    }

    pub fn contains_point(&self, px: f32, py: f32) -> bool {
        self.width > 0.5
            && self.height > 0.5
            && px >= self.x
            && px <= self.x + self.width
            && py >= self.y
            && py <= self.y + self.height
    }
}

/// Computed window-space and AppKit-local layout rectangles for the native floating bot dock view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BotDockOverlayGeometry {
    /// Window-space rect (GPUI top-left origin) of the padded overlay `NSView`.
    pub overlay_window_rect: WindowRectPx,
    /// Sprite image draw rect in AppKit bottom-left coordinates local to `overlay_window_rect`.
    pub avatar_sprite_local_rect: LocalRectPx,
    /// Interactive click/hover hit rect for the avatar button in AppKit bottom-left coordinates.
    pub avatar_hit_local_rect: LocalRectPx,
    /// Optional interactive pill rect in AppKit bottom-left coordinates when activity text is shown.
    pub pill_local_rect: Option<LocalRectPx>,
}

/// Styling payload for the optional live activity status pill rendered beside the bot avatar.
#[derive(Debug, Clone, PartialEq)]
pub struct BotDockPillStyle {
    pub label: String,
    pub bg_rgba: [f64; 4],
    pub border_rgba: [f64; 4],
    pub text_rgba: [f64; 4],
    pub dot_rgb: u32,
}

/// Converts a top-left window-space rectangle into AppKit bottom-left coordinates relative to
/// `overlay_window_rect`.
pub fn window_rect_to_overlay_local_bl(
    rect: WindowRectPx,
    overlay_window_rect: WindowRectPx,
) -> LocalRectPx {
    let lx = rect.x - overlay_window_rect.x;
    let rel_top = rect.y - overlay_window_rect.y;
    let ly = overlay_window_rect.height - rel_top - rect.height;
    LocalRectPx::from_xywh(lx, ly, rect.width, rect.height)
}

/// Computes the exact padded native overlay window rectangle and AppKit bottom-left child rects
/// from GPUI's measured `cluster_bounds`, `avatar_slot_bounds`, optional `pill_bounds`, and the
/// inner avatar sprite placement within the avatar slot.
pub fn compute_bot_dock_overlay_geometry(
    cluster_bounds: Bounds<Pixels>,
    avatar_slot_bounds: Bounds<Pixels>,
    pill_bounds: Option<Bounds<Pixels>>,
    sprite_offset_x: f32,
    sprite_offset_y: f32,
    sprite_draw_w: f32,
    sprite_draw_h: f32,
    avatar_base_size: f32,
) -> Option<BotDockOverlayGeometry> {
    let cluster = WindowRectPx::from_bounds(cluster_bounds);
    let avatar_slot = WindowRectPx::from_bounds(avatar_slot_bounds);
    if !cluster.is_valid() || !avatar_slot.is_valid() {
        return None;
    }
    let pill = pill_bounds
        .map(WindowRectPx::from_bounds)
        .filter(WindowRectPx::is_valid);

    let safe_base = if avatar_base_size.is_finite() && avatar_base_size > 1.0 {
        avatar_base_size
    } else {
        44.0
    };
    let safe_w = if sprite_draw_w.is_finite() && sprite_draw_w > 1.0 {
        sprite_draw_w
    } else {
        safe_base
    };
    let safe_h = if sprite_draw_h.is_finite() && sprite_draw_h > 1.0 {
        sprite_draw_h
    } else {
        safe_base
    };

    // The `base_size x base_size` avatar element is centered inside `avatar_slot` (`min_w(52) x 52`).
    let inner_origin_x = avatar_slot.x + (avatar_slot.width - safe_base) * 0.5;
    let inner_origin_y = avatar_slot.y + (avatar_slot.height - safe_base) * 0.5;
    let sprite_window_rect = WindowRectPx::from_xywh(
        inner_origin_x + sprite_offset_x,
        inner_origin_y + sprite_offset_y,
        safe_w,
        safe_h,
    );

    let mut min_x = cluster.x.min(avatar_slot.x).min(sprite_window_rect.x);
    let mut min_y = cluster.y.min(avatar_slot.y).min(sprite_window_rect.y);
    let mut max_x = (cluster.x + cluster.width)
        .max(avatar_slot.x + avatar_slot.width)
        .max(sprite_window_rect.x + sprite_window_rect.width);
    let mut max_y = (cluster.y + cluster.height)
        .max(avatar_slot.y + avatar_slot.height)
        .max(sprite_window_rect.y + sprite_window_rect.height);

    if let Some(p) = pill {
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x + p.width);
        max_y = max_y.max(p.y + p.height);
    }

    let pad = BOT_DOCK_OVERLAY_PAD_PX;
    let ox = (min_x - pad).max(0.0);
    let oy = (min_y - pad).max(0.0);
    let ow = ((max_x + pad) - ox).max(2.0);
    let oh = ((max_y + pad) - oy).max(2.0);
    let overlay_window_rect = WindowRectPx::from_xywh(ox, oy, ow, oh);

    let avatar_sprite_local_rect =
        window_rect_to_overlay_local_bl(sprite_window_rect, overlay_window_rect);
    let avatar_hit_local_rect = window_rect_to_overlay_local_bl(avatar_slot, overlay_window_rect);
    let pill_local_rect = pill.map(|p| window_rect_to_overlay_local_bl(p, overlay_window_rect));

    Some(BotDockOverlayGeometry {
        overlay_window_rect,
        avatar_sprite_local_rect,
        avatar_hit_local_rect,
        pill_local_rect,
    })
}

/// Returns `true` only when `(local_x, local_y)` (AppKit bottom-left coordinates inside the
/// overlay view) falls within the clickable bot avatar button or optional activity pill.
/// Transparent padding and the gap between pill and avatar return `false` so pointer events pass
/// cleanly through to the live `WKWebView` underneath.
pub fn point_hits_overlay_interactive_region(
    local_x: f32,
    local_y: f32,
    avatar_hit: LocalRectPx,
    pill_hit: Option<LocalRectPx>,
) -> bool {
    avatar_hit.contains_point(local_x, local_y)
        || pill_hit.is_some_and(|p| p.contains_point(local_x, local_y))
}

/// Converts straight-alpha BGRA8 bytes (GPUI `RenderImage` format) into premultiplied BGRA8 bytes
/// (`kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little`) for CoreGraphics `CGImage`,
/// optionally applying a smooth 1px anti-aliased circular mask.
pub fn premultiply_bgra8_for_cg(
    src: &[u8],
    width: u32,
    height: u32,
    clip_circle: bool,
) -> Vec<u8> {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if width == 0 || height == 0 || src.len() < expected {
        return Vec::new();
    }
    let mut out = vec![0u8; expected];
    let cx = (width as f32) * 0.5;
    let cy = (height as f32) * 0.5;
    let radius = (cx.min(cy) - 0.5).max(0.0);
    for y in 0..height {
        let dy = (y as f32 + 0.5) - cy;
        for x in 0..width {
            let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
            let mut a_f = f32::from(src[idx + 3]) / 255.0;
            if clip_circle && a_f > 0.0 {
                let dx = (x as f32 + 0.5) - cx;
                let dist = dx.hypot(dy);
                let cov = (radius - dist + 0.5).clamp(0.0, 1.0);
                a_f *= cov;
            }
            let a_u8 = (a_f * 255.0).round().clamp(0.0, 255.0) as u8;
            if a_u8 == 0 {
                continue;
            }
            if a_u8 == 255 && !clip_circle {
                out[idx..idx + 4].copy_from_slice(&src[idx..idx + 4]);
            } else {
                let af = f32::from(a_u8) / 255.0;
                out[idx] = (f32::from(src[idx]) * af).round().clamp(0.0, 255.0) as u8;
                out[idx + 1] = (f32::from(src[idx + 1]) * af).round().clamp(0.0, 255.0) as u8;
                out[idx + 2] = (f32::from(src[idx + 2]) * af).round().clamp(0.0, 255.0) as u8;
                out[idx + 3] = a_u8;
            }
        }
    }
    out
}

fn parse_hex_rgb_bytes(hex: &str, fallback: u32) -> [u8; 3] {
    let clean = hex.trim().trim_start_matches('#');
    let v = u32::from_str_radix(clean, 16).unwrap_or(fallback);
    [((v >> 16) & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8]
}

fn capsule_sdf(lx: f64, ly: f64, hw: f64, hh: f64) -> f64 {
    let cr = hw.min(hh);
    let bx = (hw - cr).max(0.0);
    let by = (hh - cr).max(0.0);
    let qx = (lx.abs() - bx).max(0.0);
    let qy = (ly.abs() - by).max(0.0);
    qx.hypot(qy) - cr
}

/// Software-rasterizes a `BloubFrameSample` (Flat style bot avatar) into a GPUI `RenderImage`
/// (straight-alpha BGRA8) + quantized pose hash so Flat-style bots also render cleanly over
/// native macOS `WKWebView` tabs.
pub fn rasterize_flat_bloub_render_image(
    sample: &BloubFrameSample,
    ink_hex: &str,
    pixel_size: u32,
) -> (Arc<RenderImage>, u64) {
    let sz = pixel_size.clamp(16, 256);
    let mut h = DefaultHasher::new();
    "flat_bloub_v1".hash(&mut h);
    ink_hex.hash(&mut h);
    sz.hash(&mut h);
    ((sample.silhouette.rot * 64.0).round() as i32).hash(&mut h);
    ((sample.silhouette.sx * 64.0).round() as i32).hash(&mut h);
    ((sample.silhouette.sy * 64.0).round() as i32).hash(&mut h);
    ((sample.body_alpha * 32.0).round() as i32).hash(&mut h);
    for eye in &sample.eyes {
        eye.culled.hash(&mut h);
        ((eye.alpha * 32.0).round() as i32).hash(&mut h);
        ((eye.w * 16.0).round() as i32).hash(&mut h);
        ((eye.h * 16.0).round() as i32).hash(&mut h);
        for m in eye.matrix {
            ((m * 16.0).round() as i32).hash(&mut h);
        }
    }
    let sig = h.finish() | (1u64 << 63);

    let ink = parse_hex_rgb_bytes(ink_hex, 0x0A0A0C);
    let paper = [0xF9u8, 0xF9u8, 0xF9u8];
    let body_op = sample.body_alpha.clamp(0.0, 1.0);
    let side = f64::from(sz);
    let center = side * 0.5;
    let px_per_vb = (side * 1.28) / VIEW_BOX;
    let sil = &sample.silhouette;
    let inv_sx = if sil.sx.abs() > 1e-4 { 1.0 / sil.sx } else { 1.0 };
    let inv_sy = if sil.sy.abs() > 1e-4 { 1.0 / sil.sy } else { 1.0 };
    let cos_r = (-sil.rot).cos();
    let sin_r = (-sil.rot).sin();

    let mut inv_eyes: Vec<([f64; 6], f64, f64, f64)> = Vec::with_capacity(sample.eyes.len());
    for eye in &sample.eyes {
        if eye.culled || eye.alpha <= 0.001 {
            continue;
        }
        let m = eye.matrix;
        let det = m[0] * m[3] - m[1] * m[2];
        if det.abs() < 1e-6 {
            continue;
        }
        let inv_det = 1.0 / det;
        let inv = [
            m[3] * inv_det,
            -m[1] * inv_det,
            -m[2] * inv_det,
            m[0] * inv_det,
            (m[2] * m[5] - m[3] * m[4]) * inv_det,
            (m[1] * m[4] - m[0] * m[5]) * inv_det,
        ];
        inv_eyes.push((
            inv,
            eye.w.max(0.01) * 0.5,
            eye.h.max(0.01) * 0.5,
            eye.alpha.clamp(0.0, 1.0),
        ));
    }

    let mut rgba = image::RgbaImage::new(sz, sz);
    for py in 0..sz {
        let vy = (f64::from(py) + 0.5 - center) / px_per_vb;
        for px in 0..sz {
            let vx = (f64::from(px) + 0.5 - center) / px_per_vb;
            let dx = vx - sil.cx;
            let dy = vy - sil.cy;
            let rx = (dx * cos_r - dy * sin_r) * inv_sx;
            let ry = (dx * sin_r + dy * cos_r) * inv_sy;
            let dist = rx.hypot(ry);
            let theta = ry.atan2(rx);
            let boundary = radius_at_angle(&sil.radii, theta) * RAYON;
            let edge_px = (boundary - dist) * px_per_vb;
            let body_cov = (edge_px + 0.5).clamp(0.0, 1.0) * body_op;
            if body_cov <= 0.001 {
                continue;
            }
            let mut r = f64::from(ink[0]);
            let mut g = f64::from(ink[1]);
            let mut b = f64::from(ink[2]);

            for (inv, hw, hh, alpha) in &inv_eyes {
                let lx = inv[0] * vx + inv[2] * vy + inv[4];
                let ly = inv[1] * vx + inv[3] * vy + inv[5];
                let sdf_px = capsule_sdf(lx, ly, *hw, *hh) * px_per_vb;
                let eye_cov = (0.5 - sdf_px).clamp(0.0, 1.0) * alpha;
                if eye_cov > 0.001 {
                    r = r * (1.0 - eye_cov) + f64::from(paper[0]) * eye_cov;
                    g = g * (1.0 - eye_cov) + f64::from(paper[1]) * eye_cov;
                    b = b * (1.0 - eye_cov) + f64::from(paper[2]) * eye_cov;
                }
            }

            let out_a = (body_cov * 255.0).round().clamp(0.0, 255.0) as u8;
            rgba.put_pixel(
                px,
                py,
                image::Rgba([
                    r.round().clamp(0.0, 255.0) as u8,
                    g.round().clamp(0.0, 255.0) as u8,
                    b.round().clamp(0.0, 255.0) as u8,
                    out_a,
                ]),
            );
        }
    }

    (rgba_to_gpui_render_image(rgba), sig)
}

/// Rasterizes a circular vertical linear gradient disc (premultiplied BGRA8) for non-bot human
/// peer avatars when no photo image is cached.
pub fn rasterize_peer_gradient_circle_bgra(
    grad_top: u32,
    grad_bot: u32,
    pixel_size: u32,
) -> (Vec<u8>, u32, u32, u64) {
    let sz = pixel_size.clamp(16, 256);
    let mut h = DefaultHasher::new();
    "peer_grad_v1".hash(&mut h);
    grad_top.hash(&mut h);
    grad_bot.hash(&mut h);
    sz.hash(&mut h);
    let sig = h.finish() | (1u64 << 62);

    let t_r = f32::from(((grad_top >> 16) & 0xFF) as u8);
    let t_g = f32::from(((grad_top >> 8) & 0xFF) as u8);
    let t_b = f32::from((grad_top & 0xFF) as u8);
    let b_r = f32::from(((grad_bot >> 16) & 0xFF) as u8);
    let b_g = f32::from(((grad_bot >> 8) & 0xFF) as u8);
    let b_b = f32::from((grad_bot & 0xFF) as u8);

    let mut out = vec![0u8; (sz as usize) * (sz as usize) * 4];
    let center = (sz as f32) * 0.5;
    let radius = center - 0.5;
    for y in 0..sz {
        let t = (y as f32) / (sz.saturating_sub(1).max(1) as f32);
        let r = t_r * (1.0 - t) + b_r * t;
        let g = t_g * (1.0 - t) + b_g * t;
        let b = t_b * (1.0 - t) + b_b * t;
        let dy = (y as f32 + 0.5) - center;
        for x in 0..sz {
            let dx = (x as f32 + 0.5) - center;
            let cov = (radius - dx.hypot(dy) + 0.5).clamp(0.0, 1.0);
            if cov <= 0.001 {
                continue;
            }
            let idx = ((y as usize) * (sz as usize) + (x as usize)) * 4;
            let a = (cov * 255.0).round().clamp(0.0, 255.0) as u8;
            let af = f32::from(a) / 255.0;
            out[idx] = (b * af).round().clamp(0.0, 255.0) as u8;
            out[idx + 1] = (g * af).round().clamp(0.0, 255.0) as u8;
            out[idx + 2] = (r * af).round().clamp(0.0, 255.0) as u8;
            out[idx + 3] = a;
        }
    }
    (out, sz, sz, sig)
}

fn composite_dock_3d_sprite(
    seed: &str,
    hue: Option<AvatarHue>,
    color: Option<&str>,
    mood: AvatarMood,
    pixel_size: u32,
) -> image::RgbaImage {
    let clean_seed = if seed.trim().is_empty() {
        "agent"
    } else {
        seed.trim()
    };
    let shape = PrismShapeId::from_seed(clean_seed);
    let color_hint = color
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| hue.map(AvatarHue::label));
    if let Some(candy_col) = color_hint.and_then(CandyColorId::parse) {
        let mut inp = PrismMotionInput::calm(shape, PrismColorId::PrismRainbow, 0.0).with_mood(mood);
        inp.reduced_motion = true;
        composite_candy_live(&inp, candy_col, CandyFinish::Vinyl, pixel_size)
    } else {
        let prism_col = PrismColorId::resolve(color_hint, shape, clean_seed);
        let mut inp = PrismMotionInput::calm(shape, prism_col, 0.0).with_mood(mood);
        inp.finish = PrismFinish::SilkyHolo;
        inp.reduced_motion = true;
        composite_prism_live(&inp, pixel_size)
    }
}

/// Composites up to 3 overlapping mini 3D Prism/Candy avatars in a horizontal row (premultiplied
/// BGRA8) for group-chat fullscreen dock fallback over native `WKWebView`.
pub fn rasterize_group_plush_row_bgra(
    seeds: &[(String, Option<AvatarHue>, Option<String>)],
    mood: AvatarMood,
    pixel_height: u32,
) -> (Vec<u8>, u32, u32, u64) {
    let h_px = pixel_height.clamp(24, 192);
    let count = seeds.len().clamp(1, 3);
    let step = ((h_px as f32) * 0.62).round().max(1.0) as u32;
    let w_px = h_px + step.saturating_mul((count - 1) as u32);

    let mut hasher = DefaultHasher::new();
    "group_prism_row_v2".hash(&mut hasher);
    std::mem::discriminant(&mood).hash(&mut hasher);
    h_px.hash(&mut hasher);
    for (seed, hue, color) in seeds.iter().take(count) {
        seed.hash(&mut hasher);
        hue.as_ref().map(std::mem::discriminant).hash(&mut hasher);
        color.hash(&mut hasher);
    }
    let sig = hasher.finish() | (3u64 << 61);

    let mut canvas = vec![0u8; (w_px as usize) * (h_px as usize) * 4];
    for (idx, (seed, hue, color)) in seeds.iter().take(count).enumerate() {
        let sprite = composite_dock_3d_sprite(seed, *hue, color.as_deref(), mood, h_px);
        let ox = step.saturating_mul(idx as u32);
        for sy in 0..h_px {
            for sx in 0..h_px {
                let p = sprite.get_pixel(sx, sy).0;
                if p[3] == 0 {
                    continue;
                }
                let dx = ox + sx;
                if dx >= w_px {
                    continue;
                }
                let sa = f32::from(p[3]) / 255.0;
                let sr = f32::from(p[0]) * sa;
                let sg = f32::from(p[1]) * sa;
                let sb = f32::from(p[2]) * sa;
                let di = ((sy as usize) * (w_px as usize) + (dx as usize)) * 4;
                let inv_sa = 1.0 - sa;
                let ob = sb + f32::from(canvas[di]) * inv_sa;
                let og = sg + f32::from(canvas[di + 1]) * inv_sa;
                let or_ = sr + f32::from(canvas[di + 2]) * inv_sa;
                let oa = (sa + (f32::from(canvas[di + 3]) / 255.0) * inv_sa).clamp(0.0, 1.0);
                canvas[di] = ob.round().clamp(0.0, 255.0) as u8;
                canvas[di + 1] = og.round().clamp(0.0, 255.0) as u8;
                canvas[di + 2] = or_.round().clamp(0.0, 255.0) as u8;
                canvas[di + 3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    (canvas, w_px, h_px, sig)
}

/// Renders a static fallback 3D Prism/Candy bot avatar into premultiplied BGRA8 when the live GPUI
/// avatar slot has not yet painted (e.g. first frame of switching onto a MiniApp tab).
pub fn rasterize_fallback_plush_bgra(
    seed: &str,
    hue: Option<AvatarHue>,
    color: Option<&str>,
    mood: AvatarMood,
    pixel_size: u32,
) -> (Vec<u8>, u32, u32, u64) {
    let sz = pixel_size.clamp(32, 256);
    let mut hasher = DefaultHasher::new();
    "fallback_prism_v2".hash(&mut hasher);
    seed.hash(&mut hasher);
    hue.as_ref().map(std::mem::discriminant).hash(&mut hasher);
    color.hash(&mut hasher);
    std::mem::discriminant(&mood).hash(&mut hasher);
    sz.hash(&mut hasher);
    let sig = hasher.finish() | (1u64 << 61);

    let rgba = composite_dock_3d_sprite(seed, hue, color, mood, sz);
    let mut bgra = Vec::with_capacity((sz as usize) * (sz as usize) * 4);
    for px in rgba.as_raw().chunks_exact(4) {
        let a = f32::from(px[3]) / 255.0;
        bgra.push((f32::from(px[2]) * a).round().clamp(0.0, 255.0) as u8);
        bgra.push((f32::from(px[1]) * a).round().clamp(0.0, 255.0) as u8);
        bgra.push((f32::from(px[0]) * a).round().clamp(0.0, 255.0) as u8);
        bgra.push(px[3]);
    }
    (bgra, sz, sz, sig)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    #[test]
    fn native_overlay_visibility_requires_live_macos_wkwebview_in_fullscreen_minimized_mode() {
        let base = BotDockOverlayVisibilityInput {
            is_macos_live: true,
            is_authenticated: true,
            in_chats_panel: true,
            side_panel_open: true,
            maximized: true,
            full_view_showing_bot: false,
            dock_mode: FullViewBotDockMode::MinimizedIcon,
            active_surface_is_live_wkwebview: true,
            occluded_by_shell: false,
        };
        assert!(should_show_native_bot_dock_overlay(base));

        // Must hide on non-macOS, non-fullscreen, showing Bot chat, non-WKWebView tabs,
        // non-MinimizedIcon dock modes, or when occluded by shell modals/dropdowns.
        assert!(!should_show_native_bot_dock_overlay(
            BotDockOverlayVisibilityInput {
                is_macos_live: false,
                ..base
            }
        ));
        assert!(!should_show_native_bot_dock_overlay(
            BotDockOverlayVisibilityInput {
                maximized: false,
                ..base
            }
        ));
        assert!(!should_show_native_bot_dock_overlay(
            BotDockOverlayVisibilityInput {
                full_view_showing_bot: true,
                ..base
            }
        ));
        assert!(!should_show_native_bot_dock_overlay(
            BotDockOverlayVisibilityInput {
                dock_mode: FullViewBotDockMode::ComposerBar,
                ..base
            }
        ));
        assert!(!should_show_native_bot_dock_overlay(
            BotDockOverlayVisibilityInput {
                dock_mode: FullViewBotDockMode::ExpandedChat,
                ..base
            }
        ));
        assert!(!should_show_native_bot_dock_overlay(
            BotDockOverlayVisibilityInput {
                active_surface_is_live_wkwebview: false,
                ..base
            }
        ));
        assert!(!should_show_native_bot_dock_overlay(
            BotDockOverlayVisibilityInput {
                occluded_by_shell: true,
                ..base
            }
        ));
    }

    #[test]
    fn overlay_geometry_preserves_optical_overflow_and_strict_hit_testing() {
        let cluster = Bounds::new(point(px(1100.0), px(728.0)), size(px(180.0), px(52.0)));
        let pill = Bounds::new(point(px(1100.0), px(740.0)), size(px(120.0), px(28.0)));
        let avatar_slot = Bounds::new(point(px(1228.0), px(728.0)), size(px(52.0), px(52.0)));

        // Plush sprite is ~64.8px centered inside 44px inner avatar (offset ~ -10.4px).
        let geom = compute_bot_dock_overlay_geometry(
            cluster,
            avatar_slot,
            Some(pill),
            -10.4,
            -10.4,
            64.8,
            64.8,
            44.0,
        )
        .expect("valid geometry");

        // Sprite must fit completely inside overlay_window_rect with padding on all sides.
        assert!(geom.avatar_sprite_local_rect.x >= BOT_DOCK_OVERLAY_PAD_PX - 0.5);
        assert!(geom.avatar_sprite_local_rect.y >= BOT_DOCK_OVERLAY_PAD_PX - 0.5);
        assert!(
            geom.avatar_sprite_local_rect.x + geom.avatar_sprite_local_rect.width
                <= geom.overlay_window_rect.width - BOT_DOCK_OVERLAY_PAD_PX + 0.5
        );

        // Center of avatar hit box & pill hit box must hit; padding & 8px gap must pass through.
        let av_cx = geom.avatar_hit_local_rect.x + geom.avatar_hit_local_rect.width * 0.5;
        let av_cy = geom.avatar_hit_local_rect.y + geom.avatar_hit_local_rect.height * 0.5;
        assert!(point_hits_overlay_interactive_region(
            av_cx,
            av_cy,
            geom.avatar_hit_local_rect,
            geom.pill_local_rect
        ));

        let pill_rect = geom.pill_local_rect.expect("pill rect");
        let pill_cx = pill_rect.x + pill_rect.width * 0.5;
        let pill_cy = pill_rect.y + pill_rect.height * 0.5;
        assert!(point_hits_overlay_interactive_region(
            pill_cx,
            pill_cy,
            geom.avatar_hit_local_rect,
            geom.pill_local_rect
        ));

        // 8px gap between pill and avatar must pass through to WKWebView.
        let gap_x = pill_rect.x + pill_rect.width + 4.0;
        assert!(!point_hits_overlay_interactive_region(
            gap_x,
            av_cy,
            geom.avatar_hit_local_rect,
            geom.pill_local_rect
        ));
        // Transparent outer padding corner must pass through.
        assert!(!point_hits_overlay_interactive_region(
            2.0,
            2.0,
            geom.avatar_hit_local_rect,
            geom.pill_local_rect
        ));
    }

    #[test]
    fn premultiply_bgra8_scales_rgb_and_applies_circular_clip() {
        // 4x4 half-transparent pixel [B=100, G=200, R=50, A=128]
        let mut src = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..16 {
            src.extend_from_slice(&[100, 200, 50, 128]);
        }
        let premul = premultiply_bgra8_for_cg(&src, 4, 4, false);
        assert_eq!(premul.len(), src.len());
        assert_eq!(premul[3], 128);
        assert!((i32::from(premul[0]) - 50).abs() <= 1);
        assert!((i32::from(premul[1]) - 100).abs() <= 1);
        assert!((i32::from(premul[2]) - 25).abs() <= 1);

        let clipped = premultiply_bgra8_for_cg(&src, 4, 4, true);
        // Corner pixel (0,0) is outside radius 2.0 -> alpha 0
        assert_eq!(clipped[3], 0);
        // Inner pixel (1,1) is inside radius 2.0 -> alpha preserved
        let inner = (1 * 4 + 1) * 4;
        assert_eq!(clipped[inner + 3], 128);
    }

    #[test]
    fn peer_gradient_and_group_and_fallback_plush_rasterizers_produce_visible_pixels() {
        let (peer_bgra, pw, ph, psig) = rasterize_peer_gradient_circle_bgra(0x3B82F6, 0x1D4ED8, 44);
        assert_eq!((pw, ph), (44, 44));
        assert_ne!(psig, 0);
        assert!(peer_bgra.chunks_exact(4).any(|p| p[3] > 200));

        let (plush_bgra, fw, fh, fsig) =
            rasterize_fallback_plush_bgra("bot_1_fabushi", None, None, AvatarMood::Idle, 64);
        assert_eq!((fw, fh), (64, 64));
        assert_ne!(fsig, 0);
        assert!(plush_bgra.chunks_exact(4).any(|p| p[3] > 200));

        let (grp_bgra, gw, gh, gsig) = rasterize_group_plush_row_bgra(
            &[
                ("a".to_string(), None, None),
                ("b".to_string(), None, None),
            ],
            AvatarMood::Idle,
            48,
        );
        assert!(gw > gh);
        assert_ne!(gsig, 0);
        assert!(grp_bgra.chunks_exact(4).any(|p| p[3] > 200));
    }
}
