//! Cross-platform clipboard image & local image-file extraction for the Chat Composer.
//!
//! Supports:
//! 1. GPUI `ClipboardEntry::Image` on Windows, Linux, macOS, and headless GPUI tests.
//! 2. Native macOS `NSPasteboard` (screenshots, TIFF->PNG, PNG/JPEG/WebP/GIF, Finder file URLs).
//! 3. `file:///...` clipboard URIs pointing to existing local image files.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{App, ClipboardEntry, ImageFormat};

static PASTED_IMAGE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Returns true if `path` has a recognized raster image extension.
pub fn is_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
    )
}

/// Persists pasted image bytes into a scoped temp staging directory (`fabushi_pasted_images`)
/// so the composer thumbnail preview, media uploader, and AI multimodal vision can read them.
pub fn persist_pasted_image_bytes(bytes: &[u8], ext: &str) -> Option<PathBuf> {
    if bytes.is_empty() {
        return None;
    }
    let clean_ext = match ext.to_ascii_lowercase().as_str() {
        "png" => "png",
        "jpg" | "jpeg" => "jpg",
        "webp" => "webp",
        "gif" => "gif",
        "bmp" => "bmp",
        _ => "png",
    };
    let dir = std::env::temp_dir().join("fabushi_pasted_images");
    std::fs::create_dir_all(&dir).ok()?;
    let ts_ms = chrono::Utc::now().timestamp_millis().max(0);
    let seq = PASTED_IMAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("pasted_{ts_ms}_{seq}.{clean_ext}"));
    std::fs::write(&path, bytes).ok()?;
    Some(path)
}

fn image_format_to_ext(fmt: ImageFormat) -> Option<&'static str> {
    match fmt {
        ImageFormat::Png => Some("png"),
        ImageFormat::Jpeg => Some("jpg"),
        ImageFormat::Webp => Some("webp"),
        ImageFormat::Gif => Some("gif"),
        ImageFormat::Bmp => Some("bmp"),
        // Re-encode other/unsupported raster types if possible; SVG/TIFF handled separately.
        ImageFormat::Tiff | ImageFormat::Svg => None,
    }
}

fn decode_file_uri_to_path(line: &str) -> Option<PathBuf> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("file://")?;
    let path_part = rest.strip_prefix("localhost").unwrap_or(rest);
    if path_part.is_empty() {
        return None;
    }
    // Percent-decode UTF-8 path characters (%20, CJK filenames, etc.).
    let bytes = path_part.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(val) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
            {
                decoded.push(val);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    let decoded_str = String::from_utf8(decoded).ok()?;
    let path = PathBuf::from(decoded_str);
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
mod macos_native {
    use std::ffi::c_void;
    use std::path::PathBuf;

    unsafe extern "C" {
        fn fabushi_macos_clipboard_read_file_urls(
            out_utf8: *mut *mut std::ffi::c_char,
            out_len: *mut usize,
        ) -> i32;
        fn fabushi_macos_clipboard_read_image(
            out_ptr: *mut *mut u8,
            out_len: *mut usize,
        ) -> i32;
        fn fabushi_macos_clipboard_free(ptr: *mut c_void);
    }

    pub fn read_macos_pasteboard_images() -> Vec<PathBuf> {
        // Avoid touching host NSPasteboard during offline/headless automated tests.
        if std::env::var("GPUI_OFFLINE_TEST").as_deref() == Ok("1")
            || std::env::var("GPUI_MINIAPP_HEADLESS_CHILD").is_ok()
        {
            return Vec::new();
        }

        // 1. Check Finder-copied file URLs first (prefer image files so copying a PNG/JPG in Finder
        //    pastes it as an image attachment).
        let mut urls_ptr: *mut std::ffi::c_char = std::ptr::null_mut();
        let mut urls_len: usize = 0;
        let has_urls = unsafe { fabushi_macos_clipboard_read_file_urls(&mut urls_ptr, &mut urls_len) };
        if has_urls != 0 && !urls_ptr.is_null() && urls_len > 0 {
            let slice = unsafe { std::slice::from_raw_parts(urls_ptr as *const u8, urls_len) };
            let joined = String::from_utf8_lossy(slice).to_string();
            unsafe { fabushi_macos_clipboard_free(urls_ptr as *mut c_void) };
            let files: Vec<PathBuf> = joined
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
                .filter(|p| p.is_file())
                .collect();
            if !files.is_empty() {
                return files;
            }
        }

        // 2. Check raw NSPasteboard raster data (PNG, JPEG, WEBP, GIF, or TIFF converted to PNG).
        let mut img_ptr: *mut u8 = std::ptr::null_mut();
        let mut img_len: usize = 0;
        let code = unsafe { fabushi_macos_clipboard_read_image(&mut img_ptr, &mut img_len) };
        if code > 0 && !img_ptr.is_null() && img_len > 0 {
            let bytes = unsafe { std::slice::from_raw_parts(img_ptr, img_len) }.to_vec();
            unsafe { fabushi_macos_clipboard_free(img_ptr as *mut c_void) };
            let ext = match code {
                1 => "png",
                2 => "jpg",
                3 => "webp",
                4 => "gif",
                _ => "png",
            };
            if let Some(saved) = super::persist_pasted_image_bytes(&bytes, ext) {
                return vec![saved];
            }
        }
        Vec::new()
    }
}

/// Extracts pasted raster image(s) or `file://` image paths from a GPUI [`ClipboardItem`].
pub fn extract_image_paths_from_clipboard_item(item: &gpui::ClipboardItem) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in item.entries() {
        if let ClipboardEntry::Image(img) = entry {
            if img.bytes.is_empty() {
                continue;
            }
            if let Some(ext) = image_format_to_ext(img.format) {
                if let Some(saved) = persist_pasted_image_bytes(&img.bytes, ext) {
                    out.push(saved);
                }
            } else if let Ok(dyn_img) = image::load_from_memory(&img.bytes) {
                let mut png_buf = std::io::Cursor::new(Vec::new());
                if dyn_img
                    .write_to(&mut png_buf, image::ImageFormat::Png)
                    .is_ok()
                {
                    if let Some(saved) = persist_pasted_image_bytes(&png_buf.into_inner(), "png") {
                        out.push(saved);
                    }
                }
            }
        }
    }
    if !out.is_empty() {
        return out;
    }

    // Check `file:///...` URI list in clipboard text (Linux/X11/Wayland/some macOS tools).
    if let Some(text) = item.text() {
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if !lines.is_empty() && lines.iter().all(|l| l.starts_with("file://")) {
            let paths: Vec<PathBuf> = lines
                .into_iter()
                .filter_map(decode_file_uri_to_path)
                .filter(|p| is_image_path(p))
                .collect();
            if !paths.is_empty() {
                return paths;
            }
        }
    }

    out
}

/// Extracts pasted image(s) or local image file paths from the clipboard, returning staged
/// local file paths ready to attach into the composer. Returns empty if clipboard only holds text.
pub fn read_clipboard_image_paths(cx: &App) -> Vec<PathBuf> {
    // 1. GPUI cross-platform clipboard entries (works on Windows, Linux, macOS, and GPUI tests).
    if let Some(item) = cx.read_from_clipboard() {
        let extracted = extract_image_paths_from_clipboard_item(&item);
        if !extracted.is_empty() {
            return extracted;
        }
    }

    // 2. Native macOS NSPasteboard fallback (handles screenshots, Safari/WeChat TIFF, Finder Cmd+C).
    #[cfg(target_os = "macos")]
    {
        let native = macos_native::read_macos_pasteboard_images();
        if !native.is_empty() {
            return native;
        }
    }

    Vec::new()
}
