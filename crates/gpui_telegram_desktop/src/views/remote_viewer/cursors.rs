//! Reusable multi-cursor Agent presence overlay and live `gpui::RenderImage` frame decoders.
//!
//! Shared across [`crate::views::ComputerWorkbench`], chat-bound CUA floating software windows
//! (`shell_floating_cua`), and the borderless always-on-top System PiP window (`cua_pip_window`).

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use fabushi_remote_engine::cursor_motion::{
    anchor_behind_pointer, click_squish_scale, idle_float_offset, key_combo_chip_alpha,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::AgentCursorPresenceDto;
use gpui_telegram_proto::remote_control_contracts::CursorShape;

use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::computer_workbench::remote_viewer::geometry::RenderedImageRect;

/// Maximum decoded image byte budget for a single incoming frame (16 MiB) to prevent OOM.
pub const MAX_CUA_FRAME_DECODED_BYTES: usize = 16 * 1024 * 1024;

/// Maximum raw base64 payload accepted for frame decoding (12 MiB).
pub const MAX_CUA_FRAME_B64_BYTES: usize = 12 * 1024 * 1024;

/// Maximum frame dimension accepted for raw BGRA8/RGBA8 upload.
pub const MAX_CUA_FRAME_DIMENSION: u32 = 8192;

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Converts owned packed straight-alpha BGRA8 bytes directly into a GPUI [`RenderImage`]
/// without copying the underlying pixel buffer.
pub fn raw_bgra8_owned_to_render_image(
    width: u32,
    height: u32,
    bgra8: Vec<u8>,
) -> Option<Arc<gpui::RenderImage>> {
    if width == 0
        || height == 0
        || width > MAX_CUA_FRAME_DIMENSION
        || height > MAX_CUA_FRAME_DIMENSION
    {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if expected > MAX_CUA_FRAME_DECODED_BYTES || bgra8.len() != expected {
        return None;
    }
    let img_buf = image::RgbaImage::from_raw(width, height, bgra8)?;
    Some(Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
        img_buf,
    )])))
}

/// Converts packed straight-alpha BGRA8 bytes directly into a GPUI [`RenderImage`].
pub fn raw_bgra8_to_render_image(
    width: u32,
    height: u32,
    bgra8: &[u8],
) -> Option<Arc<gpui::RenderImage>> {
    if width == 0
        || height == 0
        || width > MAX_CUA_FRAME_DIMENSION
        || height > MAX_CUA_FRAME_DIMENSION
    {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if expected > MAX_CUA_FRAME_DECODED_BYTES || bgra8.len() != expected {
        return None;
    }
    raw_bgra8_owned_to_render_image(width, height, bgra8.to_vec())
}

/// Converts packed RGBA8 bytes into a BGRA8 GPUI [`RenderImage`] (`pixel.swap(0, 2)`).
pub fn raw_rgba8_to_render_image(
    width: u32,
    height: u32,
    rgba8: &[u8],
) -> Option<Arc<gpui::RenderImage>> {
    if width == 0
        || height == 0
        || width > MAX_CUA_FRAME_DIMENSION
        || height > MAX_CUA_FRAME_DIMENSION
    {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if expected > MAX_CUA_FRAME_DECODED_BYTES || rgba8.len() != expected {
        return None;
    }
    let mut img_buf = image::RgbaImage::from_raw(width, height, rgba8.to_vec())?;
    for px in img_buf.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Some(Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
        img_buf,
    )])))
}

/// Decodes encoded image bytes (PNG, JPEG, WebP, GIF) into a BGRA8 GPUI [`RenderImage`]
/// alongside `(width, height)`.
pub fn decode_encoded_bytes_to_render_image(
    bytes: &[u8],
) -> Option<(Arc<gpui::RenderImage>, u32, u32)> {
    if bytes.is_empty() || bytes.len() > MAX_CUA_FRAME_DECODED_BYTES {
        return None;
    }
    let dyn_img = image::load_from_memory(bytes).ok()?;
    let width = dyn_img.width();
    let height = dyn_img.height();
    if width == 0
        || height == 0
        || width > MAX_CUA_FRAME_DIMENSION
        || height > MAX_CUA_FRAME_DIMENSION
    {
        return None;
    }
    let total = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if total > MAX_CUA_FRAME_DECODED_BYTES {
        return None;
    }
    let mut rgba = dyn_img.to_rgba8();
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2); // RGBA -> BGRA for GPUI RenderImage
    }
    Some((
        Arc::new(gpui::RenderImage::new(vec![image::Frame::new(rgba)])),
        width,
        height,
    ))
}

/// Decodes a base64-encoded frame payload (`png`, `jpeg`, `webp`, `bgra8`, `rgba8`) into a
/// live GPUI [`RenderImage`] plus `(width, height)`.
///
/// For raw pixel codecs (`bgra8` / `rgba8`), `hint_width` and `hint_height` must be positive.
pub fn decode_frame_payload_to_render_image(
    codec: &str,
    payload_b64: &str,
    hint_width: u32,
    hint_height: u32,
) -> Option<(Arc<gpui::RenderImage>, u32, u32)> {
    let trimmed = payload_b64.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CUA_FRAME_B64_BYTES {
        return None;
    }
    // Accept full data URLs seamlessly if a producer emits one.
    if let Some((img, w, h)) = decode_data_url_to_render_image(trimmed) {
        return Some((img, w, h));
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(trimmed))
        .ok()?;
    let lower = codec.trim().to_ascii_lowercase();
    if lower == "bgra" || lower == "bgra8" || lower == "raw_bgra8" {
        let img = raw_bgra8_owned_to_render_image(hint_width, hint_height, raw)?;
        return Some((img, hint_width, hint_height));
    }
    if lower == "rgba" || lower == "rgba8" || lower == "raw_rgba8" {
        let img = raw_rgba8_to_render_image(hint_width, hint_height, &raw)?;
        return Some((img, hint_width, hint_height));
    }
    decode_encoded_bytes_to_render_image(&raw)
}

/// Decodes a `data:image/<fmt>;base64,...` URL into a BGRA8 GPUI [`RenderImage`] and dimensions.
pub fn decode_data_url_to_render_image(
    data_url: &str,
) -> Option<(Arc<gpui::RenderImage>, u32, u32)> {
    let rest = data_url.trim().strip_prefix("data:image/")?;
    let (meta, b64) = rest.split_once(',')?;
    if !meta.to_ascii_lowercase().contains(";base64") {
        return None;
    }
    if b64.is_empty() || b64.len() > MAX_CUA_FRAME_B64_BYTES {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(b64.trim()))
        .ok()?;
    decode_encoded_bytes_to_render_image(&bytes)
}

/// Replaces `slot` with `next_frame` and enqueues the replaced `RenderImage` for deferred GPU
/// sprite-atlas cleanup so continuous live streaming never leaks GPU textures.
pub fn replace_render_image_slot(
    slot: &mut Option<Arc<gpui::RenderImage>>,
    next_frame: Option<Arc<gpui::RenderImage>>,
) {
    if let Some(prev) = std::mem::replace(slot, next_frame) {
        crate::ui::enqueue_evicted_render_image(prev);
    }
}

/// Parses an optional hex color string (`"#5288C1"`, `"5288c1"`) into `0xRRGGBB`.
pub fn parse_cursor_hex_color(raw: Option<&str>, fallback: u32) -> u32 {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return fallback;
    };
    let clean = s.strip_prefix('#').unwrap_or(s);
    if clean.len() == 6 {
        u32::from_str_radix(clean, 16).unwrap_or(fallback)
    } else {
        fallback
    }
}

/// Returns the deterministic crisp glyph representing any of the 14 semantic [`CursorShape`]s.
pub fn cursor_shape_glyph(shape: Option<CursorShape>, raw_shape: &str) -> &'static str {
    let resolved = shape
        .or_else(|| CursorShape::parse_opt(raw_shape))
        .unwrap_or(CursorShape::Arrow);
    match resolved {
        CursorShape::Arrow => "↖",
        CursorShape::IBeam => "I",
        CursorShape::Pointer => "👆",
        CursorShape::Grab => "✋",
        CursorShape::Grabbing => "✊",
        CursorShape::Crosshair => "✛",
        CursorShape::Move => "✥",
        CursorShape::ResizeNs => "↕",
        CursorShape::ResizeEw => "↔",
        CursorShape::ResizeNesw => "↗",
        CursorShape::ResizeNwse => "↘",
        CursorShape::Wait => "⏳",
        CursorShape::Progress => "◌",
        CursorShape::NotAllowed => "⊘",
    }
}

/// Deterministic vibrant per-session accent color so concurrent agents remain visually distinct.
pub fn cursor_session_color_hex(session_id: &str, is_human: bool, fallback_accent: u32) -> u32 {
    if is_human {
        return 0x38BDF8;
    }
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return fallback_accent;
    }
    const PALETTE: [u32; 6] = [
        0x3B82F6, // electric blue
        0x10B981, // emerald
        0x8B5CF6, // violet
        0xF59E0B, // amber
        0xEC4899, // rose
        0x06B6D4, // cyan
    ];
    let mut hash: u32 = 2166136261;
    for b in trimmed.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(16777619);
    }
    PALETTE[(hash as usize) % PALETTE.len()]
}

/// Computed 120Hz-aligned visual metrics for rendering a single agent/human cursor overlay.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorVisualMetrics {
    pub shape: CursorShape,
    pub glyph: &'static str,
    pub idle_dx: f32,
    pub idle_dy: f32,
    pub squish_scale: f32,
    pub show_click_ripple: bool,
    pub ripple_progress: f32,
    pub comet_anchor_dx: f32,
    pub comet_anchor_dy: f32,
    pub key_combo_alpha: f32,
}

fn is_click_like_action(action: Option<&str>) -> bool {
    let Some(raw) = action.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let low = raw.to_ascii_lowercase();
    low.contains("click")
        || low.contains("press")
        || low.contains("tap")
        || low.contains("drag")
        || low == "down"
        || low == "mouse_down"
}

/// Evaluates living 4s idle float (zeroed during click/drag/type), click squish, expanding click
/// ripple, behind-tip comet anchor, and transient key-combo HUD chip alpha for `cursor`.
pub fn cursor_visual_state(cursor: &AgentCursorPresenceDto, now_ms: i64) -> CursorVisualMetrics {
    let shape = cursor
        .cursor_shape
        .or_else(|| CursorShape::parse_opt(&cursor.shape))
        .unwrap_or(CursorShape::Arrow);
    let glyph = cursor_shape_glyph(Some(shape), &cursor.shape);

    let age_ms = if cursor.updated_at_ms > 0 && now_ms >= cursor.updated_at_ms {
        (now_ms - cursor.updated_at_ms) as u64
    } else {
        0
    };
    let age_sec = age_ms as f64 / 1000.0;
    let is_click = is_click_like_action(cursor.active_action.as_deref());
    let has_active = cursor
        .active_action
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());

    // Ease idle float to exact 0.0 during active click/drag/type so hotspot stays pixel-accurate.
    let click_proximity = if is_click && age_ms < 450 {
        1.0
    } else if has_active && age_ms < 250 {
        0.85
    } else {
        0.0
    };
    let float = idle_float_offset(now_ms as f64 / 1000.0, click_proximity);
    let squish_scale = if is_click && age_ms < 260 {
        click_squish_scale(age_sec)
    } else {
        1.0
    };
    let show_click_ripple = is_click && age_ms < 420;
    let ripple_progress = if show_click_ripple {
        (age_ms as f32 / 420.0).clamp(0.05, 1.0)
    } else {
        0.0
    };
    // Anchor comet tail 16pt behind pointer heading (-3π/4 diagonal default for pointer arrow).
    let trail_pt = anchor_behind_pointer(0.0, 0.0, -std::f64::consts::FRAC_PI_4 * 3.0);
    let key_combo_alpha = if cursor
        .key_combo_chip
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        key_combo_chip_alpha(age_ms)
    } else {
        0.0
    };

    CursorVisualMetrics {
        shape,
        glyph,
        idle_dx: float.dx_pt as f32,
        idle_dy: float.dy_pt as f32,
        squish_scale,
        show_click_ripple,
        ripple_progress,
        comet_anchor_dx: trail_pt.x as f32,
        comet_anchor_dy: trail_pt.y as f32,
        key_combo_alpha,
    }
}

/// Resolves normalized `(nx, ny)` in `[0.0, 1.0]` for plotting `cursor` inside a single-window
/// or full-desktop frame rectangle:
/// - Prefers explicit finite normalized `(cursor.nx, cursor.ny)` (already window-relative when
///   `cua_runtime` emitted a window-targeted cursor).
/// - If `(nx, ny)` is unset `(0.0, 0.0)` while real `(x, y)` and `target_window_bounds = [bx, by, bw, bh]`
///   are present, derives window-relative normalized coordinates cleanly so cursors never pin to `(0, 0)`.
pub fn resolve_cursor_normalized_xy(cursor: &AgentCursorPresenceDto) -> (f32, f32) {
    let has_valid_norm = cursor.nx.is_finite()
        && cursor.ny.is_finite()
        && (cursor.nx > 0.0 || cursor.ny > 0.0 || (cursor.x == 0 && cursor.y == 0));
    if has_valid_norm {
        return (cursor.nx.clamp(0.0, 1.0), cursor.ny.clamp(0.0, 1.0));
    }
    if let Some([bx, by, bw, bh]) = cursor.target_window_bounds {
        if bw > 0 && bh > 0 {
            let local_x = if cursor.x >= bx && cursor.x <= bx.saturating_add(bw) {
                cursor.x - bx
            } else {
                cursor.x
            };
            let local_y = if cursor.y >= by && cursor.y <= by.saturating_add(bh) {
                cursor.y - by
            } else {
                cursor.y
            };
            return (
                (local_x as f32 / bw as f32).clamp(0.0, 1.0),
                (local_y as f32 / bh as f32).clamp(0.0, 1.0),
            );
        }
    }
    (
        if cursor.nx.is_finite() {
            cursor.nx.clamp(0.0, 1.0)
        } else {
            0.0
        },
        if cursor.ny.is_finite() {
            cursor.ny.clamp(0.0, 1.0)
        } else {
            0.0
        },
    )
}

/// Returns `true` when `cursor` represents a local human takeover presence entry that would
/// duplicate the user's own native zero-latency OS mouse pointer during interactive takeover.
pub fn is_local_human_takeover_cursor(cursor: &AgentCursorPresenceDto) -> bool {
    cursor.is_human
        || cursor.session_id.starts_with("cua-float-human-")
        || cursor.session_id.starts_with(
            fabushi_remote_engine::control_lease::LOCAL_HUMAN_TAKEOVER_CONTROLLER_PREFIX,
        )
        || cursor
            .label
            .to_ascii_lowercase()
            .contains("human takeover")
}

/// Filters cursor presence entries for a live CUA viewport:
/// - In `Watch` mode (`is_interactive == false`), preserves all active Agent/remote cursors.
/// - In `Interactive` takeover mode (`is_interactive == true`), suppresses redundant local human
///   cursor ghosts so the user sees only their crisp native OS pointer.
pub fn filter_cursors_for_cua_viewport(
    cursors: &[AgentCursorPresenceDto],
    is_interactive: bool,
) -> Vec<AgentCursorPresenceDto> {
    if !is_interactive {
        return cursors.to_vec();
    }
    cursors
        .iter()
        .filter(|c| !is_local_human_takeover_cursor(c))
        .cloned()
        .collect()
}

/// Renders animated multiplayer AI/human cursors over a viewport frame rectangle with:
/// - All 14 semantic [`CursorShape`] glyphs
/// - 28pt soft radial halo + crisp white outline
/// - Behind-tip comet trail dots when moving/acting
/// - Expanding click ripple + click squish
/// - Transient `key_combo_chip` (`⌘C`, `↩`) + `delivery_chip` (`Background`/`Auto`) + `target_chip`
///
/// Used natively by `ComputerWorkbench`, chat-bound floating CUA software windows, and
/// always-on-top System PiP windows.
pub fn render_agent_cursors_overlay_layer(
    cursors: &[AgentCursorPresenceDto],
    frame_rect: Option<RenderedImageRect>,
    pal: &TdesktopThemePalette,
    lang: &str,
    id_prefix: &'static str,
    compact: bool,
) -> Option<AnyElement> {
    if cursors.is_empty() {
        return None;
    }
    let now_ms = now_epoch_ms();
    let mut layer = div().absolute().inset_0();
    if let Some(rect) = frame_rect {
        for (idx, cursor) in cursors.iter().take(16).enumerate() {
            let metrics = cursor_visual_state(cursor, now_ms);
            let (norm_x, norm_y) = resolve_cursor_normalized_xy(cursor);
            let pin_x = (rect.x + norm_x * rect.width + metrics.idle_dx)
                .clamp(0.0, (rect.x + rect.width).max(0.0));
            let pin_y = (rect.y + norm_y * rect.height + metrics.idle_dy)
                .clamp(0.0, (rect.y + rect.height).max(0.0));
            let pin_color = cursor_session_color_hex(&cursor.session_id, cursor.is_human, pal.accent);
            let label = if cursor.label.trim().is_empty() {
                if cursor.is_human {
                    tr_str(lang, "用户", "Human").to_string()
                } else {
                    tr_str(lang, "Fabushi 助手", "Fabushi Agent").to_string()
                }
            } else {
                cursor.label.clone()
            };
            let action_badge = cursor
                .active_action
                .as_deref()
                .or(cursor.badge.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let delivery_chip = cursor
                .delivery_chip
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let target_chip = cursor
                .target_chip
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let key_combo = cursor
                .key_combo_chip
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && metrics.key_combo_alpha > 0.05)
                .map(ToString::to_string);

            // 28pt soft radial halo (scaled cleanly in compact PiP mode).
            let halo_sz = if compact { 24.0 } else { 28.0 };
            let core_sz = (if compact { 14.0 } else { 16.0 }) * metrics.squish_scale;
            let ripple_sz = halo_sz + metrics.ripple_progress * (if compact { 18.0 } else { 24.0 });
            let ripple_alpha = (1.0 - metrics.ripple_progress) * 0.72;

            // Comet trail behind the pointer tip for active agent motion.
            if !cursor.is_human && action_badge.is_some() {
                for step in 1..=2u8 {
                    let frac = f32::from(step) * 0.45;
                    let tx = (pin_x + metrics.comet_anchor_dx * frac).max(0.0);
                    let ty = (pin_y + metrics.comet_anchor_dy * frac).max(0.0);
                    let sz = if step == 1 { 6.0 } else { 4.0 };
                    let alpha = if step == 1 { 0.36 } else { 0.18 };
                    layer = layer.child(
                        div()
                            .absolute()
                            .left(px((tx - sz * 0.5).max(0.0)))
                            .top(px((ty - sz * 0.5).max(0.0)))
                            .w(px(sz))
                            .h(px(sz))
                            .rounded(px(999.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pin_color, alpha)),
                    );
                }
            }

            // Expanding click ripple ring centered on the pointer hotspot.
            if metrics.show_click_ripple {
                layer = layer.child(
                    div()
                        .absolute()
                        .left(px((pin_x - ripple_sz * 0.5).max(0.0)))
                        .top(px((pin_y - ripple_sz * 0.5).max(0.0)))
                        .w(px(ripple_sz))
                        .h(px(ripple_sz))
                        .rounded(px(999.0))
                        .border_2()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(
                            pin_color,
                            ripple_alpha,
                        )),
                );
            }

            layer = layer.child(
                div()
                    .id((id_prefix, idx))
                    .absolute()
                    .left(px((pin_x - halo_sz * 0.5).max(0.0)))
                    .top(px((pin_y - halo_sz * 0.5).max(0.0)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        // 28pt soft radial halo + white-outlined 14-shape cursor core
                        div()
                            .w(px(halo_sz))
                            .h(px(halo_sz))
                            .rounded(px(999.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pin_color, 0.14))
                            .border_1()
                            .border_color(TdesktopThemePalette::rgba_with_alpha(pin_color, 0.58))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .w(px(core_sz))
                                    .h(px(core_sz))
                                    .rounded(px(999.0))
                                    .bg(rgb(pin_color))
                                    .border_1()
                                    .border_color(rgb(0xFFFFFF))
                                    .shadow_lg()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(if compact { 8.5 } else { 9.5 }))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .child(metrics.glyph),
                            ),
                    )
                    .child(
                        div()
                            .px(px(if compact { 5.0 } else { 6.5 }))
                            .py(px(if compact { 1.5 } else { 2.0 }))
                            .rounded(px(6.0))
                            .bg(rgba(0x0B1120EB))
                            .border_1()
                            .border_color(rgb(pin_color))
                            .shadow_lg()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(if compact { 9.0 } else { 10.0 }))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xF8FAFC))
                                    .child(label),
                            )
                            .when_some(action_badge, |pill, act| {
                                pill.child(
                                    div()
                                        .px(px(4.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(
                                            pin_color, 0.28,
                                        ))
                                        .text_size(px(8.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(0xE2E8F0))
                                        .child(act),
                                )
                            })
                            .when_some(delivery_chip, |pill, deliv| {
                                pill.child(
                                    div()
                                        .px(px(4.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(0x10B981, 0.26))
                                        .text_size(px(8.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xA7F3D0))
                                        .child(deliv),
                                )
                            })
                            .when_some(target_chip, |pill, target| {
                                pill.child(
                                    div()
                                        .px(px(4.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .border_1()
                                        .border_color(rgba(0xFFFFFF2E))
                                        .text_size(px(8.5))
                                        .text_color(rgb(0xCBD5E1))
                                        .child(target),
                                )
                            })
                            .when_some(key_combo, |pill, combo| {
                                pill.child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(
                                            0xF59E0B,
                                            0.32 * metrics.key_combo_alpha,
                                        ))
                                        .border_1()
                                        .border_color(TdesktopThemePalette::rgba_with_alpha(
                                            0xFBBF24,
                                            0.85 * metrics.key_combo_alpha,
                                        ))
                                        .text_size(px(9.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(0xFEF3C7))
                                        .child(combo),
                                )
                            }),
                    ),
            );
        }
    }
    Some(layer.into_any_element())
}

