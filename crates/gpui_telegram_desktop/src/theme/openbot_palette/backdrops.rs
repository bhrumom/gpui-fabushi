//! GPUI canvas & LRU custom-backdrop renderer; all 6 procedural pixel-art scenes and
//! pure-Rust rasterizer re-exported directly from `fabushi_ui_specs::theme`.

pub use fabushi_ui_specs::theme::backdrop_core::*;
pub use fabushi_ui_specs::theme::backdrop_scenes::*;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use gpui::prelude::*;
use gpui::{
    canvas, div, img, point, px, rgba, Bounds, ObjectFit, PathBuilder, Pixels, RenderImage, Window,
};
use serde::{Deserialize, Serialize};

use super::tokens::OpenBotColorScheme;

pub const BACKDROP_FRAME_MS: u64 = 100;
pub const CUSTOM_BACKDROP_IMAGE_LIMIT: usize = 20 * 1024 * 1024;
pub const CUSTOM_BACKDROP_VIDEO_LIMIT: usize = 100 * 1024 * 1024;
pub const CUSTOM_BACKDROP_PAGE_LIMIT: usize = 8 * 1024 * 1024;
pub const CUSTOM_BACKDROP_CAPACITY: usize = 12;
pub const CUSTOM_BACKDROP_SCRIM_ALPHA: f64 = 0.35;
pub const CUSTOM_BACKDROP_NAME_LIMIT: usize = 80;
pub const CHAT_VISUAL_FRAME_SANDBOX: &str = "allow-scripts allow-forms";

pub const CHAT_BACKDROP_SCENES: [ChatBackdropScene; 6] = [
    ChatBackdropScene::Pond,
    ChatBackdropScene::Jellyfish,
    ChatBackdropScene::Sunset,
    ChatBackdropScene::Snowfall,
    ChatBackdropScene::Fireflies,
    ChatBackdropScene::Coast,
];

fn paint_backdrop_raster_paths(
    bounds: Bounds<Pixels>,
    raster: &ChatBackdropRaster,
    window: &mut Window,
) {
    let origin_x = f32::from(bounds.origin.x);
    let origin_y = f32::from(bounds.origin.y);
    let max_x = origin_x + f32::from(bounds.size.width);
    let max_y = origin_y + f32::from(bounds.size.height);
    let cell_f = raster.cell_px.max(1) as f32;
    let gw = raster.grid_w as usize;
    let gh = raster.grid_h as usize;

    let mut color_spans: HashMap<u32, Vec<(f32, f32, f32, f32)>> = HashMap::new();
    let mut color_order: Vec<u32> = Vec::new();

    for gy in 0..gh {
        let y0 = origin_y + (gy as f32) * cell_f;
        if y0 >= max_y {
            break;
        }
        let y1 = (y0 + cell_f).min(max_y);
        let mut gx = 0_usize;
        while gx < gw {
            let off = (gy * gw + gx) * 4;
            let packed = ((raster.rgba_pixels[off] as u32) << 24)
                | ((raster.rgba_pixels[off + 1] as u32) << 16)
                | ((raster.rgba_pixels[off + 2] as u32) << 8)
                | (raster.rgba_pixels[off + 3] as u32);
            let run_start = gx;
            gx += 1;
            while gx < gw {
                let next_off = (gy * gw + gx) * 4;
                let next_packed = ((raster.rgba_pixels[next_off] as u32) << 24)
                    | ((raster.rgba_pixels[next_off + 1] as u32) << 16)
                    | ((raster.rgba_pixels[next_off + 2] as u32) << 8)
                    | (raster.rgba_pixels[next_off + 3] as u32);
                if next_packed != packed {
                    break;
                }
                gx += 1;
            }
            let x0 = origin_x + (run_start as f32) * cell_f;
            if x0 >= max_x {
                break;
            }
            let x1 = (origin_x + (gx as f32) * cell_f).min(max_x);
            let entry = color_spans.entry(packed).or_insert_with(|| {
                color_order.push(packed);
                Vec::new()
            });
            entry.push((x0, y0, x1, y1));
        }
    }

    for packed in color_order {
        let Some(spans) = color_spans.get(&packed) else {
            continue;
        };
        let mut builder = PathBuilder::fill();
        for &(x0, y0, x1, y1) in spans {
            builder.move_to(point(px(x0), px(y0)));
            builder.line_to(point(px(x1), px(y0)));
            builder.line_to(point(px(x1), px(y1)));
            builder.line_to(point(px(x0), px(y1)));
            builder.close();
        }
        if let Ok(path) = builder.build() {
            window.paint_path(path, rgba(packed));
        }
    }
}

pub fn render_chat_backdrop_at(
    scene: ChatBackdropScene,
    scheme: OpenBotColorScheme,
    elapsed_override_sec: Option<f64>,
    reduced_motion: bool,
) -> gpui::Div {
    static BACKDROP_START: OnceLock<Instant> = OnceLock::new();
    let base = parse_backdrop_css_color(scene.base_hex(scheme)).unwrap_or([15, 36, 38, 255]);
    let base_packed = ((base[0] as u32) << 24)
        | ((base[1] as u32) << 16)
        | ((base[2] as u32) << 8)
        | (base[3] as u32);

    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .bg(rgba(base_packed))
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let window_focused = window.is_window_active() || window.is_window_hovered();
                    let vw = f32::from(bounds.size.width).max(6.0).ceil() as u32;
                    let vh = f32::from(bounds.size.height).max(6.0).ceil() as u32;
                    let elapsed_sec = if reduced_motion || !window_focused {
                        BACKDROP_STILL_TIME
                    } else if let Some(explicit) = elapsed_override_sec {
                        explicit
                    } else {
                        let start = BACKDROP_START.get_or_init(Instant::now);
                        let ms = start.elapsed().as_millis() as u64;
                        let quantized_ms = (ms / BACKDROP_FRAME_MS) * BACKDROP_FRAME_MS;
                        (quantized_ms as f64) / 1000.0
                    };
                    let raster =
                        rasterize_chat_backdrop(scene, scheme, vw, vh, elapsed_sec, reduced_motion);
                    paint_backdrop_raster_paths(bounds, &raster, window);
                    if !reduced_motion && elapsed_override_sec.is_none() && window_focused {
                        crate::components::bloub_avatar::live_avatar::schedule_throttled_window_frame(
                            window, cx, 10,
                        );
                    }
                },
            )
            .size_full(),
        )
}

pub fn render_chat_backdrop(
    scene: ChatBackdropScene,
    scheme: OpenBotColorScheme,
    reduced_motion: bool,
) -> gpui::Div {
    render_chat_backdrop_at(scene, scheme, None, reduced_motion)
}

pub const CUSTOM_BACKDROP_IMAGE_TYPES: [&str; 5] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/avif",
];
pub const CUSTOM_BACKDROP_VIDEO_TYPES: [&str; 2] = ["video/mp4", "video/webm"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CustomBackdropKind {
    Image,
    Video,
    Page,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomBackdropError {
    UnsupportedOrOversized {
        mime_type: String,
        size_bytes: usize,
    },
    NotFound(String),
    DecodeFailed(String),
}

impl std::fmt::Display for CustomBackdropError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedOrOversized {
                mime_type,
                size_bytes,
            } => write!(
                f,
                "This file cannot be a backdrop (mime={mime_type}, bytes={size_bytes})."
            ),
            Self::NotFound(id) => write!(f, "Custom backdrop not found: {id}"),
            Self::DecodeFailed(reason) => write!(f, "Failed to decode custom backdrop: {reason}"),
        }
    }
}

impl std::error::Error for CustomBackdropError {}

pub fn custom_backdrop_kind(mime_type: &str, size_bytes: usize) -> Option<CustomBackdropKind> {
    let normalized = mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if CUSTOM_BACKDROP_IMAGE_TYPES.contains(&normalized.as_str()) {
        return (size_bytes <= CUSTOM_BACKDROP_IMAGE_LIMIT).then_some(CustomBackdropKind::Image);
    }
    if CUSTOM_BACKDROP_VIDEO_TYPES.contains(&normalized.as_str()) {
        return (size_bytes <= CUSTOM_BACKDROP_VIDEO_LIMIT).then_some(CustomBackdropKind::Video);
    }
    if normalized == "text/html" {
        return (size_bytes <= CUSTOM_BACKDROP_PAGE_LIMIT).then_some(CustomBackdropKind::Page);
    }
    None
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatBackdropBubbles {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yours: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<String>,
}

fn is_avatar_hex_color(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value.as_bytes()[1..]
            .iter()
            .all(|byte| byte.is_ascii_hexdigit())
}

fn is_valid_requester_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'@' | b'-'))
}

fn find_meta_tag_by_name(html: &str, target_name: &str) -> Option<(usize, usize, Option<String>)> {
    let bytes = html.as_bytes();
    let mut cursor = 0_usize;
    while cursor + 5 < bytes.len() {
        let Some(rel_lt) = html[cursor..].find('<') else {
            break;
        };
        let lt = cursor + rel_lt;
        if lt + 5 >= bytes.len() {
            break;
        }
        let after_lt = &html[lt + 1..];
        if after_lt.len() < 4 || !after_lt[..4].eq_ignore_ascii_case("meta") {
            cursor = lt + 1;
            continue;
        }
        let boundary = bytes[lt + 5];
        if !boundary.is_ascii_whitespace() && boundary != b'/' && boundary != b'>' {
            cursor = lt + 5;
            continue;
        }
        let mut idx = lt + 5;
        let mut quote: Option<u8> = None;
        let mut gt_opt = None;
        while idx < bytes.len() {
            let b = bytes[idx];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                gt_opt = Some(idx);
                break;
            }
            idx += 1;
        }
        let Some(gt) = gt_opt else {
            break;
        };
        let attrs = &html[lt + 5..gt];
        let (meta_name, meta_content) = parse_meta_name_and_content(attrs);
        if meta_name
            .as_deref()
            .is_some_and(|n| n.eq_ignore_ascii_case(target_name))
        {
            return Some((lt, gt + 1, meta_content));
        }
        cursor = gt + 1;
    }
    None
}

fn parse_meta_name_and_content(attrs: &str) -> (Option<String>, Option<String>) {
    let bytes = attrs.as_bytes();
    let mut i = 0_usize;
    let mut found_name = None;
    let mut found_content = None;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'-' | b':'))
        {
            i += 1;
        }
        if i == name_start {
            i += 1;
            continue;
        }
        let attr_key = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let attr_val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            let val = &attrs[val_start..i];
            if i < bytes.len() {
                i += 1;
            }
            Some(val.to_string())
        } else {
            let val_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
                i += 1;
            }
            Some(attrs[val_start..i].to_string())
        };
        if attr_key.eq_ignore_ascii_case("name") {
            found_name = attr_val;
        } else if attr_key.eq_ignore_ascii_case("content") {
            found_content = attr_val;
        }
    }
    (found_name, found_content)
}

fn with_leading_meta(page: &str, tag: &str) -> String {
    let trimmed = page.trim_start();
    let ws_len = page.len() - trimmed.len();
    if trimmed
        .as_bytes()
        .get(..9)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"<!doctype"))
    {
        if let Some(rel_gt) = trimmed.find('>') {
            let end = ws_len + rel_gt + 1;
            return format!("{}{}{}", &page[..end], tag, &page[end..]);
        }
    }
    format!("{tag}{page}")
}

/// Parses `<meta name="openbot-bubbles" content="yours=#rrggbb; agents=#rrggbb">` from HTML.
pub fn parse_chat_backdrop_bubbles(html: &str) -> Option<ChatBackdropBubbles> {
    let (_, _, content_opt) = find_meta_tag_by_name(html, "openbot-bubbles")?;
    let content = content_opt?;
    let mut bubbles = ChatBackdropBubbles::default();
    for part in content.split(';') {
        let Some((raw_k, raw_v)) = part.split_once('=') else {
            continue;
        };
        let key = raw_k.trim().to_ascii_lowercase();
        let color = raw_v.trim().to_ascii_lowercase();
        if !is_avatar_hex_color(&color) {
            continue;
        }
        match key.as_str() {
            "yours" => bubbles.yours = Some(color),
            "agents" => bubbles.agents = Some(color),
            _ => {}
        }
    }
    if bubbles.yours.is_none() && bubbles.agents.is_none() {
        None
    } else {
        Some(bubbles)
    }
}

pub fn with_chat_backdrop_bubbles(html: &str, bubbles: &ChatBackdropBubbles) -> String {
    let page = if let Some((start, end, _)) = find_meta_tag_by_name(html, "openbot-bubbles") {
        format!("{}{}", &html[..start], &html[end..])
    } else {
        html.to_string()
    };
    let mut parts = Vec::new();
    if let Some(ref yours) = bubbles.yours {
        parts.push(format!("yours={yours}"));
    }
    if let Some(ref agents) = bubbles.agents {
        parts.push(format!("agents={agents}"));
    }
    if parts.is_empty() {
        return page;
    }
    let tag = format!(
        "<meta name=\"openbot-bubbles\" content=\"{}\">",
        parts.join("; ")
    );
    with_leading_meta(&page, &tag)
}

/// Parses `<meta name="openbot-backdrop-for" content="...">` requester IDs (default `["signed-out"]`).
pub fn parse_chat_backdrop_requesters(html: &str) -> Vec<String> {
    let ids: Vec<String> = find_meta_tag_by_name(html, "openbot-backdrop-for")
        .and_then(|(_, _, content)| content)
        .map(|raw| {
            raw.split_whitespace()
                .filter(|token| is_valid_requester_id(token))
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        vec!["signed-out".to_string()]
    } else {
        ids
    }
}

pub fn with_chat_backdrop_requesters(html: &str, ids: &[String]) -> String {
    let mut page = html.to_string();
    while let Some((start, end, _)) = find_meta_tag_by_name(&page, "openbot-backdrop-for") {
        page = format!("{}{}", &page[..start], &page[end..]);
    }
    let filtered: Vec<&str> = ids
        .iter()
        .map(String::as_str)
        .filter(|id| is_valid_requester_id(id))
        .collect();
    let content = if filtered.is_empty() {
        "signed-out".to_string()
    } else {
        filtered.join(" ")
    };
    let tag = format!("<meta name=\"openbot-backdrop-for\" content=\"{content}\">");
    with_leading_meta(&page, &tag)
}

pub fn chat_bubble_color<'a>(
    backdrop: Option<&'a ChatBackdropBubbles>,
    author_kind: &str,
    own_chat_color: Option<&'a str>,
    agent_chat_color: Option<&'a str>,
) -> Option<&'a str> {
    let themed = match author_kind {
        "you" => backdrop.and_then(|b| b.yours.as_deref()),
        "agent" => backdrop.and_then(|b| b.agents.as_deref()),
        _ => None,
    };
    themed.or(own_chat_color).or(agent_chat_color)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomBackdropSummary {
    pub id: String,
    pub name: String,
    pub kind: CustomBackdropKind,
    pub created_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomBackdropEntry {
    pub id: String,
    pub name: String,
    pub kind: CustomBackdropKind,
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub created_at_ms: u64,
    pub bubbles: Option<ChatBackdropBubbles>,
    pub requesters: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum CustomBackdropSource {
    Image {
        url: String,
    },
    Video {
        url: String,
        paused: bool,
    },
    Page {
        src: Option<String>,
        html: Option<String>,
    },
}

#[derive(Debug, Clone, Default)]
pub struct CustomBackdropModel {
    entries: HashMap<String, CustomBackdropEntry>,
    lru_order: VecDeque<String>,
    active_id: Option<String>,
    next_seq: u64,
}

impl CustomBackdropModel {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn capacity(&self) -> usize {
        CUSTOM_BACKDROP_CAPACITY
    }

    pub const fn scrim_alpha(&self) -> f64 {
        CUSTOM_BACKDROP_SCRIM_ALPHA
    }

    /// Computes `color-mix(in srgb, var(--openbot-bg-canvas) 35%, transparent)` (`chat-backdrop.css:L30`).
    pub fn scrim_css(&self, canvas_hex: &str) -> String {
        let [r, g, b, _] = parse_backdrop_css_color(canvas_hex).unwrap_or([26, 26, 26, 255]);
        format!("rgba({r}, {g}, {b}, 0.35)")
    }

    pub fn set_active_id(&mut self, active_id: Option<String>) {
        if let Some(ref id) = active_id {
            if self.entries.contains_key(id) {
                self.touch_lru(id);
            }
        }
        self.active_id = active_id;
    }

    pub fn active_id(&self) -> Option<&str> {
        self.active_id.as_deref()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn touch_lru(&mut self, id: &str) {
        self.lru_order.retain(|item| item != id);
        self.lru_order.push_back(id.to_string());
    }

    pub fn add(
        &mut self,
        id: Option<String>,
        name: &str,
        mime_type: &str,
        bytes: Vec<u8>,
        created_at_ms: u64,
    ) -> Result<String, CustomBackdropError> {
        let Some(kind) = custom_backdrop_kind(mime_type, bytes.len()) else {
            return Err(CustomBackdropError::UnsupportedOrOversized {
                mime_type: mime_type.to_string(),
                size_bytes: bytes.len(),
            });
        };

        self.next_seq = self.next_seq.saturating_add(1);
        let entry_id = id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("custom-backdrop-{}", self.next_seq));

        let trimmed_name: String = name
            .trim()
            .chars()
            .take(CUSTOM_BACKDROP_NAME_LIMIT)
            .collect();
        let resolved_name = if trimmed_name.is_empty() {
            mime_type.to_string()
        } else {
            trimmed_name
        };

        let (bubbles, requesters) = if kind == CustomBackdropKind::Page {
            let html = String::from_utf8_lossy(&bytes);
            (
                parse_chat_backdrop_bubbles(&html),
                parse_chat_backdrop_requesters(&html),
            )
        } else {
            (None, Vec::new())
        };

        if !self.entries.contains_key(&entry_id) {
            while self.entries.len() >= CUSTOM_BACKDROP_CAPACITY {
                let active_ref = self.active_id.as_deref();
                let evict_pos = self
                    .lru_order
                    .iter()
                    .position(|cand| Some(cand.as_str()) != active_ref)
                    .unwrap_or(0);
                if let Some(evicted_id) = self.lru_order.remove(evict_pos) {
                    self.entries.remove(&evicted_id);
                    evict_cached_custom_backdrop_image(&evicted_id);
                } else {
                    break;
                }
            }
        } else {
            evict_cached_custom_backdrop_image(&entry_id);
        }

        let entry = CustomBackdropEntry {
            id: entry_id.clone(),
            name: resolved_name,
            kind,
            mime_type: mime_type.to_string(),
            bytes,
            created_at_ms,
            bubbles,
            requesters,
        };
        self.entries.insert(entry_id.clone(), entry);
        self.touch_lru(&entry_id);
        Ok(entry_id)
    }

    pub fn get(&mut self, id: &str) -> Option<&CustomBackdropEntry> {
        if self.entries.contains_key(id) {
            self.touch_lru(id);
        }
        self.entries.get(id)
    }

    pub fn peek(&self, id: &str) -> Option<&CustomBackdropEntry> {
        self.entries.get(id)
    }

    pub fn remove(&mut self, id: &str) -> bool {
        self.lru_order.retain(|item| item != id);
        if self.active_id.as_deref() == Some(id) {
            self.active_id = None;
        }
        evict_cached_custom_backdrop_image(id);
        self.entries.remove(id).is_some()
    }

    pub fn summaries(&self) -> Vec<CustomBackdropSummary> {
        let mut out: Vec<CustomBackdropSummary> = self
            .entries
            .values()
            .map(|entry| CustomBackdropSummary {
                id: entry.id.clone(),
                name: entry.name.clone(),
                kind: entry.kind,
                created_at: entry.created_at_ms,
            })
            .collect();
        out.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    pub const fn video_should_pause(reduced_motion: bool, document_hidden: bool) -> bool {
        reduced_motion || document_hidden
    }

    pub fn decode_image_render_image(
        entry: &CustomBackdropEntry,
    ) -> Result<Arc<RenderImage>, CustomBackdropError> {
        let decoded = image::load_from_memory(&entry.bytes)
            .map_err(|err| CustomBackdropError::DecodeFailed(err.to_string()))?;
        let mut rgba_buf = decoded.into_rgba8();
        let (w, h) = rgba_buf.dimensions();
        if w == 0 || h == 0 {
            return Err(CustomBackdropError::DecodeFailed(
                "zero-dimension image".to_string(),
            ));
        }
        for pixel in rgba_buf.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        Ok(Arc::new(RenderImage::new(vec![image::Frame::new(
            rgba_buf,
        )])))
    }

    pub fn cached_image_render_image(
        entry: &CustomBackdropEntry,
    ) -> Result<Arc<RenderImage>, CustomBackdropError> {
        let fp = custom_backdrop_fingerprint(entry);
        let cache = custom_backdrop_image_cache();
        {
            let mut guard = cache.lock();
            if let Some(pos) = guard
                .iter()
                .rposition(|(id, cached_fp, _)| id == &entry.id && *cached_fp == fp)
            {
                if let Some(hit) = guard.remove(pos) {
                    let img = Arc::clone(&hit.2);
                    guard.push_back(hit);
                    return Ok(img);
                }
            }
        }
        let decoded = Self::decode_image_render_image(entry)?;
        let mut guard = cache.lock();
        if let Some(pos) = guard.iter().rposition(|(id, _, _)| id == &entry.id) {
            if let Some((_, _, old_img)) = guard.remove(pos) {
                crate::ui::enqueue_evicted_render_image(old_img);
            }
        }
        while guard.len() >= MAX_CUSTOM_BACKDROP_IMAGE_CACHE {
            if let Some((_, _, evicted)) = guard.pop_front() {
                crate::ui::enqueue_evicted_render_image(evicted);
            }
        }
        guard.push_back((entry.id.clone(), fp, Arc::clone(&decoded)));
        Ok(decoded)
    }

    pub fn render_custom_backdrop(
        &self,
        id: &str,
        canvas_hex: &str,
        _reduced_motion: bool,
    ) -> gpui::Div {
        let [cr, cg, cb, _] = parse_backdrop_css_color(canvas_hex).unwrap_or([26, 26, 26, 255]);
        let canvas_packed = ((cr as u32) << 24) | ((cg as u32) << 16) | ((cb as u32) << 8) | 0xFF;
        let scrim_alpha_byte = (CUSTOM_BACKDROP_SCRIM_ALPHA * 255.0).round() as u32;
        let scrim_packed = ((cr as u32) << 24)
            | ((cg as u32) << 16)
            | ((cb as u32) << 8)
            | (scrim_alpha_byte & 0xFF);

        let mut root = div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .bg(rgba(canvas_packed));

        if let Some(entry) = self.entries.get(id) {
            if entry.kind == CustomBackdropKind::Image {
                if let Ok(render_img) = Self::cached_image_render_image(entry) {
                    root = root.child(img(render_img).size_full().object_fit(ObjectFit::Cover));
                }
            }
        }

        root.child(div().absolute().inset_0().bg(rgba(scrim_packed)))
    }
}

const MAX_CUSTOM_BACKDROP_IMAGE_CACHE: usize = 16;

type CachedBackdropEntry = (String, (usize, u64, u64), Arc<RenderImage>);

fn custom_backdrop_image_cache() -> &'static parking_lot::Mutex<VecDeque<CachedBackdropEntry>> {
    static CACHE: OnceLock<parking_lot::Mutex<VecDeque<CachedBackdropEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| parking_lot::Mutex::new(VecDeque::with_capacity(MAX_CUSTOM_BACKDROP_IMAGE_CACHE)))
}

fn custom_backdrop_fingerprint(entry: &CustomBackdropEntry) -> (usize, u64, u64) {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    let bytes = entry.bytes.as_slice();
    bytes.len().hash(&mut hasher);
    let head = bytes.get(..bytes.len().min(64)).unwrap_or(&[]);
    head.hash(&mut hasher);
    if bytes.len() > 64 {
        let tail_start = bytes.len().saturating_sub(64);
        bytes[tail_start..].hash(&mut hasher);
    }
    (bytes.len(), entry.created_at_ms, hasher.finish())
}

fn evict_cached_custom_backdrop_image(id: &str) {
    let mut guard = custom_backdrop_image_cache().lock();
    let mut i = 0;
    while i < guard.len() {
        if guard[i].0 == id {
            if let Some((_, _, evicted)) = guard.remove(i) {
                crate::ui::enqueue_evicted_render_image(evicted);
            }
        } else {
            i += 1;
        }
    }
}

