//! Desktop UI primitives coordinator re-exporting and driving `crate::components::ui`.

pub use crate::components::ui::*;

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use gpui::{App, RenderImage, Rgba, Window};

const MAX_PENDING_EVICTED_IMAGES: usize = 512;

fn evicted_render_image_queue() -> &'static parking_lot::Mutex<Vec<Arc<RenderImage>>> {
    static EVICTED: OnceLock<parking_lot::Mutex<Vec<Arc<RenderImage>>>> = OnceLock::new();
    EVICTED.get_or_init(|| parking_lot::Mutex::new(Vec::new()))
}

/// Enqueues an evicted `RenderImage` so the next desktop frame releases its GPU atlas texture
/// via [`Window::drop_image`]. Capped to avoid unbounded growth in headless test runs.
pub fn enqueue_evicted_render_image(img: Arc<RenderImage>) {
    let mut guard = evicted_render_image_queue().lock();
    if guard.len() >= MAX_PENDING_EVICTED_IMAGES {
        let excess = guard.len() + 1 - MAX_PENDING_EVICTED_IMAGES;
        guard.drain(..excess);
    }
    guard.push(img);
}

/// Enqueues multiple evicted `RenderImage` handles for deferred GPU atlas release.
pub fn enqueue_evicted_render_images(images: impl IntoIterator<Item = Arc<RenderImage>>) {
    let mut iter = images.into_iter().peekable();
    if iter.peek().is_none() {
        return;
    }
    let mut guard = evicted_render_image_queue().lock();
    guard.extend(iter);
    if guard.len() > MAX_PENDING_EVICTED_IMAGES {
        let excess = guard.len() - MAX_PENDING_EVICTED_IMAGES;
        guard.drain(..excess);
    }
}

/// Drains all queued evicted `RenderImage` handles.
pub fn drain_evicted_render_images() -> Vec<Arc<RenderImage>> {
    let mut guard = evicted_render_image_queue().lock();
    if guard.is_empty() {
        Vec::new()
    } else {
        std::mem::take(&mut *guard)
    }
}

/// Drains the global evicted-image queue and schedules exclusive GPU atlas drops on `window`.
pub fn defer_drop_evicted_render_images(window: &Window) {
    let drained = drain_evicted_render_images();
    if !drained.is_empty() {
        defer_drop_exclusive_images(window, drained);
    }
}

/// Deduplicates `RenderImage` handles by [`gpui::ImageId`] (dropping duplicate `Arc` clones before
/// checking `Arc::strong_count`) and retains only images whose caller holds the sole remaining
/// strong reference (`Arc::strong_count <= 1`).
///
/// Prevents dropping GPU sprite-atlas textures that are still shared with caches or sibling views,
/// and prevents calling `drop_image` more than once for the same image handle.
pub fn filter_exclusive_render_images(
    images: impl IntoIterator<Item = Arc<RenderImage>>,
) -> Vec<Arc<RenderImage>> {
    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for img in images {
        if seen.insert(img.id) {
            unique.push(img);
        }
    }
    unique.retain(|img| Arc::strong_count(img) <= 1);
    unique
}

/// Schedules GPU sprite-atlas release for exclusively-owned `RenderImage` handles on the next
/// frame via [`Window::on_next_frame`].
///
/// Never drops textures mid-paint of the current frame, preventing invalidation of `AtlasTile`
/// references already recorded in `window.next_frame.scene`.
pub fn defer_drop_exclusive_images(
    window: &Window,
    images: impl IntoIterator<Item = Arc<RenderImage>>,
) {
    let candidates = filter_exclusive_render_images(images);
    if candidates.is_empty() {
        return;
    }
    window.on_next_frame(move |win, cx| {
        for img in candidates {
            if Arc::strong_count(&img) <= 1 {
                cx.drop_image(img, Some(win));
            }
        }
    });
}

/// Drops a single `RenderImage` from all windows' sprite atlases only when the caller holds the
/// sole remaining `Arc` reference (`Arc::strong_count <= 1`).
pub fn drop_exclusive_image_app(cx: &mut App, image: Arc<RenderImage>) {
    if Arc::strong_count(&image) <= 1 {
        cx.drop_image(image, None);
    }
}

/// Deduplicates and drops multiple `RenderImage` handles from all windows' sprite atlases,
/// releasing only images with no remaining external `Arc` holders.
pub fn drop_exclusive_images_app(
    cx: &mut App,
    images: impl IntoIterator<Item = Arc<RenderImage>>,
) {
    for img in filter_exclusive_render_images(images) {
        cx.drop_image(img, None);
    }
}

/// Runtime helper adapter bridging WCAG contrast, unread badge formatting, and frame palette checks.
#[derive(Debug, Clone, Copy, Default)]
pub struct UiShellToolkit;

impl UiShellToolkit {
    pub fn new() -> Self {
        Self
    }

    /// Formats unread counter badges for dialogs, folders, and rail pills.
    pub fn format_badge_count(&self, unread: i32, has_mention: bool, narrow: bool) -> String {
        UnreadCounterFormat::format(unread, has_mention, narrow)
    }

    /// Formats large subscriber/view counts (`1.2K`, `4M`) via Telegram Desktop metrics rules.
    pub fn format_compact_count(&self, total: i64) -> String {
        UnreadCounterFormat::format_short(total)
    }

    /// Returns WCAG AA high-contrast foreground color (black or white) for a 24-bit RGB hex surface.
    pub fn contrast_text_for_hex(&self, bg_hex: u32) -> Rgba {
        let r = ((bg_hex >> 16) & 0xFF) as u8;
        let g = ((bg_hex >> 8) & 0xFF) as u8;
        let b = (bg_hex & 0xFF) as u8;
        ColorContrast::optimal_text_color(r, g, b)
    }

    /// Selects active light or dark desktop titlebar palette tokens.
    pub fn window_frame_palette(&self, is_dark: bool) -> WindowPalette {
        if is_dark {
            WindowPalette::dark()
        } else {
            WindowPalette::light()
        }
    }
}

#[cfg(test)]
mod image_drop_tests {
    use super::*;

    fn dummy_render_image() -> Arc<RenderImage> {
        let rgba = ::image::RgbaImage::from_pixel(2, 2, ::image::Rgba([0, 0, 0, 255]));
        Arc::new(RenderImage::new(vec![::image::Frame::new(rgba)]))
    }

    #[test]
    fn filter_exclusive_dedups_duplicates_and_skips_externally_shared() {
        let exclusive = dummy_render_image();
        let exclusive_id = exclusive.id;
        let exclusive_dup = Arc::clone(&exclusive);

        let shared_cache_holder = dummy_render_image();
        let shared_clone_1 = Arc::clone(&shared_cache_holder);
        let shared_clone_2 = Arc::clone(&shared_cache_holder);

        let result = filter_exclusive_render_images([
            exclusive,
            exclusive_dup,
            shared_clone_1,
            shared_clone_2,
        ]);

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].id, exclusive_id);
        assert_eq!(Arc::strong_count(&result[0]), 1);
        assert_eq!(Arc::strong_count(&shared_cache_holder), 1);
    }
}
