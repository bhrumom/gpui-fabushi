//! Reusable multi-cursor Agent presence overlay and live `gpui::RenderImage` frame decoders.
//!
//! Shared across [`crate::views::ComputerWorkbench`], chat-bound CUA floating software windows
//! (`shell_floating_cua`), and the borderless always-on-top System PiP window (`cua_pip_window`).

use std::sync::Arc;

use base64::Engine as _;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::AgentCursorPresenceDto;

use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::computer_workbench::remote_viewer::geometry::RenderedImageRect;

/// Maximum decoded image byte budget for a single incoming frame (16 MiB) to prevent OOM.
pub const MAX_CUA_FRAME_DECODED_BYTES: usize = 16 * 1024 * 1024;

/// Maximum raw base64 payload accepted for frame decoding (12 MiB).
pub const MAX_CUA_FRAME_B64_BYTES: usize = 12 * 1024 * 1024;

/// Maximum frame dimension accepted for raw BGRA8/RGBA8 upload.
pub const MAX_CUA_FRAME_DIMENSION: u32 = 8192;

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
    let img_buf = image::RgbaImage::from_raw(width, height, bgra8.to_vec())?;
    Some(Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
        img_buf,
    )])))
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
        let img = raw_bgra8_to_render_image(hint_width, hint_height, &raw)?;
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

/// Renders animated multiplayer AI/human cursors over a viewport frame rectangle.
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
    let mut layer = div().absolute().inset_0();
    if let Some(rect) = frame_rect {
        for (idx, cursor) in cursors.iter().take(16).enumerate() {
            let pin_x = rect.x + cursor.nx.clamp(0.0, 1.0) * rect.width;
            let pin_y = rect.y + cursor.ny.clamp(0.0, 1.0) * rect.height;
            let fallback_color = if cursor.is_human { 0x38BDF8 } else { pal.accent };
            let pin_color = parse_cursor_hex_color(None, fallback_color);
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
            let has_active_action = action_badge.is_some();

            let dot_sz = if compact { 8.0 } else { 10.0 };
            let halo_sz = if has_active_action {
                dot_sz + 10.0
            } else {
                dot_sz + 6.0
            };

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
                        div()
                            .w(px(halo_sz))
                            .h(px(halo_sz))
                            .rounded(px(999.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                pin_color,
                                if has_active_action { 0.34 } else { 0.22 },
                            ))
                            .border_1()
                            .border_color(TdesktopThemePalette::rgba_with_alpha(pin_color, 0.72))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .w(px(dot_sz))
                                    .h(px(dot_sz))
                                    .rounded(px(999.0))
                                    .bg(rgb(pin_color))
                                    .border_1()
                                    .border_color(rgb(0xFFFFFF))
                                    .shadow_lg(),
                            ),
                    )
                    .child(
                        div()
                            .px(px(if compact { 5.0 } else { 6.0 }))
                            .py(px(if compact { 1.5 } else { 2.0 }))
                            .rounded(px(6.0))
                            .bg(rgba(0x0B1120E6))
                            .border_1()
                            .border_color(rgb(pin_color))
                            .shadow_lg()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(if compact { 9.5 } else { 10.0 }))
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
                                        .text_size(px(9.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(0xE2E8F0))
                                        .child(act),
                                )
                            }),
                    ),
            );
        }
    }
    Some(layer.into_any_element())
}
