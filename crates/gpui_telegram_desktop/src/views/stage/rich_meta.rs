//! Sidecar Rich Metadata for ConversationStage Messages.
//! Preserves 100% compatibility with existing `MessageItemModel` struct literals & `MessageContent` matches.

use gpui::{ImageSource, Resource};
use std::collections::HashMap;
use std::path::PathBuf;

use super::entities::RichEntity;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardHeader {
    pub sender_name: String,
    pub peer_id: Option<u64>,
    pub origin_date: Option<String>,
    pub via_bot: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebPageMeta {
    pub url: String,
    pub site_name: Option<String>,
    pub title: String,
    pub description: String,
    pub thumb_url: Option<String>,
    pub has_instant_view: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DocumentMeta {
    pub file_name: String,
    pub mime_type: String,
    pub file_size_bytes: u64,
    pub download_url: String,
    pub local_path: Option<String>,
    pub is_downloading: bool,
    pub download_progress: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactMeta {
    pub first_name: String,
    pub last_name: String,
    pub phone_number: String,
    pub user_id: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct MessageRichMeta {
    pub entities: Vec<RichEntity>,
    pub forward_from: Option<ForwardHeader>,
    pub views_count: Option<u32>,
    pub edit_date: Option<String>,
    pub timestamp_unix: i64,
    pub date_group_label: Option<String>,
    pub local_media_path: Option<String>,
    pub avatar_url: Option<String>,
    pub webpage: Option<WebPageMeta>,
    pub document: Option<DocumentMeta>,
    pub contact: Option<ContactMeta>,
    pub quiz_explanation: Option<String>,
    pub translated_text: Option<String>,
    pub translated_lang: Option<String>,
    pub show_translation: bool,
    pub is_silent: bool,
    pub scheduled_at: Option<i64>,
    pub is_spoiler_media: bool,
    pub grouped_id: Option<i64>,
    pub invert_caption: bool,
    pub via_bot_id: Option<i64>,
    pub via_bot_username: Option<String>,
    pub post_author: Option<String>,
    pub poll_id: Option<u64>,
    pub poll_allows_multiple: bool,
    pub poll_selected_ids: Vec<u32>,
    pub poll_is_anonymous: bool,
    pub poll_hide_results_until_close: bool,
    pub poll_close_date: Option<i64>,
    pub poll_revoting_disabled: bool,
    pub reaction_voters: HashMap<String, Vec<u64>>,
    pub discussion_chat_id: Option<u64>,
    pub comments_count: Option<u32>,
    pub html_widget_url: Option<String>,
    pub html_widget_bot_id: Option<u64>,
    pub html_widget_state_json: Option<String>,
}

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};
use parking_lot::Mutex;

/// Cache TTL during which hot-path lookups avoid redundant `stat()` syscalls.
const LOCAL_FILE_CACHE_TTL: Duration = Duration::from_secs(60);

/// Thread-safe bounded O(1) HashMap LRU registry mapping uploaded/downloaded `file_id` -> local
/// cached file path so optimistic photo bubbles, PTS echo messages, and reloaded history render
/// crisply on Frame 1 with zero per-frame `stat()` syscalls on cache hits.
const MAX_LOCAL_MEDIA_PATH_ENTRIES: usize = 512;

struct CachedMediaPath {
    path: PathBuf,
    verified_at: Option<Instant>,
    last_used_tick: u64,
}

#[derive(Default)]
struct LocalMediaPathCache {
    entries: HashMap<String, CachedMediaPath>,
    tick: u64,
}

static LOCAL_MEDIA_PATH_CACHE: OnceLock<Mutex<LocalMediaPathCache>> = OnceLock::new();

pub fn register_local_media_path(file_id: &str, path: PathBuf) {
    let trimmed = file_id.trim();
    if trimmed.is_empty() {
        return;
    }
    let verified_at = path.is_file().then(Instant::now);
    invalidate_local_file_render_image(&path);
    let cache = LOCAL_MEDIA_PATH_CACHE.get_or_init(|| {
        Mutex::new(LocalMediaPathCache {
            entries: HashMap::with_capacity(MAX_LOCAL_MEDIA_PATH_ENTRIES),
            tick: 0,
        })
    });
    let mut guard = cache.lock();
    guard.tick = guard.tick.wrapping_add(1);
    let tick = guard.tick;
    if guard.entries.len() >= MAX_LOCAL_MEDIA_PATH_ENTRIES && !guard.entries.contains_key(trimmed) {
        if let Some(oldest_key) = guard
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used_tick)
            .map(|(k, _)| k.clone())
        {
            guard.entries.remove(&oldest_key);
        }
    }
    guard.entries.insert(
        trimmed.to_string(),
        CachedMediaPath {
            path,
            verified_at,
            last_used_tick: tick,
        },
    );
}

pub fn lookup_local_media_path(file_id: &str) -> Option<PathBuf> {
    let trimmed = file_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cache = LOCAL_MEDIA_PATH_CACHE.get_or_init(|| {
        Mutex::new(LocalMediaPathCache {
            entries: HashMap::with_capacity(MAX_LOCAL_MEDIA_PATH_ENTRIES),
            tick: 0,
        })
    });
    let (path, needs_verify) = {
        let mut guard = cache.lock();
        let next_tick = guard.tick.wrapping_add(1);
        let entry = guard.entries.get_mut(trimmed)?;
        entry.last_used_tick = next_tick;
        let fresh = entry
            .verified_at
            .is_some_and(|t| t.elapsed() < LOCAL_FILE_CACHE_TTL);
        let p = entry.path.clone();
        guard.tick = next_tick;
        (p, !fresh)
    };
    if !needs_verify {
        return Some(path);
    }
    if path.is_file() {
        let mut guard = cache.lock();
        if let Some(entry) = guard.entries.get_mut(trimmed) {
            if entry.path == path {
                entry.verified_at = Some(Instant::now());
            }
        }
        Some(path)
    } else {
        let mut guard = cache.lock();
        if guard.entries.get(trimmed).is_some_and(|e| e.path == path) {
            guard.entries.remove(trimmed);
        }
        None
    }
}

struct CachedFileImageEntry {
    image: Arc<gpui::RenderImage>,
    size_bytes: u64,
    modified: Option<SystemTime>,
    cached_at: Instant,
    last_used_tick: u64,
}

#[derive(Default)]
struct LocalFileImageCache {
    entries: HashMap<PathBuf, CachedFileImageEntry>,
    tick: u64,
}

const MAX_LOCAL_FILE_RENDER_IMAGES: usize = 64;
static LOCAL_FILE_RENDER_IMAGE_CACHE: OnceLock<Mutex<LocalFileImageCache>> = OnceLock::new();

/// Explicitly invalidates a cached local file [`gpui::RenderImage`] (e.g. after overwriting a path).
pub fn invalidate_local_file_render_image(path: &std::path::Path) {
    if let Some(cache) = LOCAL_FILE_RENDER_IMAGE_CACHE.get() {
        let mut guard = cache.lock();
        if let Some(removed) = guard.entries.remove(path) {
            crate::ui::enqueue_evicted_render_image(removed.image);
        }
    }
}

/// Synchronously decodes a local raster image file (PNG/JPEG/WebP/GIF/BMP) into a cached
/// BGRA8 [`gpui::RenderImage`] so composer attachment thumbnails and chat photo bubbles render
/// immediately on Frame 1 without async `ImageAssetLoader` blank frames.
///
/// Cache hits are `O(1)` via `HashMap` and perform **0 `stat()` syscalls** within the TTL window.
pub fn cached_local_file_render_image(path: &std::path::Path) -> Option<Arc<gpui::RenderImage>> {
    let cache = LOCAL_FILE_RENDER_IMAGE_CACHE.get_or_init(|| {
        Mutex::new(LocalFileImageCache {
            entries: HashMap::with_capacity(MAX_LOCAL_FILE_RENDER_IMAGES),
            tick: 0,
        })
    });
    // Fast O(1) hit path: zero PathBuf allocation, zero `stat()` syscalls within TTL.
    {
        let mut guard = cache.lock();
        let next_tick = guard.tick.wrapping_add(1);
        if let Some(entry) = guard.entries.get_mut(path) {
            if entry.cached_at.elapsed() < LOCAL_FILE_CACHE_TTL {
                entry.last_used_tick = next_tick;
                let hit = Arc::clone(&entry.image);
                guard.tick = next_tick;
                return Some(hit);
            }
        }
    }

    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > 24 * 1024 * 1024 {
        invalidate_local_file_render_image(path);
        return None;
    }
    let size_key = meta.len();
    let modified = meta.modified().ok();
    // TTL refresh without re-decoding if file size and mtime are unchanged.
    {
        let mut guard = cache.lock();
        let next_tick = guard.tick.wrapping_add(1);
        if let Some(entry) = guard.entries.get_mut(path) {
            if entry.size_bytes == size_key && entry.modified == modified {
                entry.cached_at = Instant::now();
                entry.last_used_tick = next_tick;
                let hit = Arc::clone(&entry.image);
                guard.tick = next_tick;
                return Some(hit);
            }
        }
    }

    let bytes = std::fs::read(path).ok()?;
    let dyn_img = image::load_from_memory(&bytes).ok()?;
    let mut rgba = dyn_img.into_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let render_img = Arc::new(gpui::RenderImage::new(vec![image::Frame::new(rgba)]));
    let path_buf = path.to_path_buf();
    let mut guard = cache.lock();
    guard.tick = guard.tick.wrapping_add(1);
    let tick = guard.tick;
    if let Some(old) = guard.entries.remove(&path_buf) {
        crate::ui::enqueue_evicted_render_image(old.image);
    }
    while guard.entries.len() >= MAX_LOCAL_FILE_RENDER_IMAGES {
        let oldest_key = guard
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used_tick)
            .map(|(k, _)| k.clone());
        match oldest_key {
            Some(k) => {
                if let Some(evicted) = guard.entries.remove(&k) {
                    crate::ui::enqueue_evicted_render_image(evicted.image);
                }
            }
            None => break,
        }
    }
    guard.entries.insert(
        path_buf,
        CachedFileImageEntry {
            image: Arc::clone(&render_img),
            size_bytes: size_key,
            modified,
            cached_at: Instant::now(),
            last_used_tick: tick,
        },
    );
    Some(render_img)
}

pub type MessageMetaMap = HashMap<u64, MessageRichMeta>;

/// Build a safe GPUI `ImageSource` from either a local cached file (synchronous BGRA8 `RenderImage`)
/// or an HTTP(S)/file URL.
pub fn resolve_image_source(url: &str, local_path: Option<&str>) -> Option<ImageSource> {
    if let Some(lp) = local_path {
        let trimmed = lp.trim();
        if !trimmed.is_empty() {
            let p = std::path::Path::new(trimmed);
            if let Some(render_img) = cached_local_file_render_image(p) {
                return Some(ImageSource::Render(render_img));
            }
            if p.is_file() {
                return Some(ImageSource::Resource(Resource::Path(Arc::from(
                    PathBuf::from(trimmed),
                ))));
            }
        }
    }
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(cached) = lookup_local_media_path(trimmed) {
        if let Some(render_img) = cached_local_file_render_image(&cached) {
            return Some(ImageSource::Render(render_img));
        }
        return Some(ImageSource::Resource(Resource::Path(Arc::from(cached))));
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") || trimmed.starts_with("file://") {
        return Some(ImageSource::Resource(Resource::Uri(trimmed.to_string().into())));
    }
    let p = std::path::Path::new(trimmed);
    if let Some(render_img) = cached_local_file_render_image(p) {
        return Some(ImageSource::Render(render_img));
    }
    if p.is_file() {
        return Some(ImageSource::Resource(Resource::Path(Arc::from(
            PathBuf::from(trimmed),
        ))));
    }
    None
}

pub fn format_view_count(count: u32) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f32 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}K", count as f32 / 1_000.0)
    } else {
        count.to_string()
    }
}

pub fn format_file_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.0} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}
