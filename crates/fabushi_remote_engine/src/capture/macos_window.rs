//! macOS single-window offscreen capture (CUA 2.0).
//!
//! Captures a target window cleanly by `CGWindowID` without raising it, switching Spaces,
//! or cropping the full desktop over an occluded window:
//! 1. **Active Space / occluded**: ScreenCaptureKit `SCContentFilter initWithDesktopIndependentWindow:`
//!    + `SCScreenshotManager captureImageWithFilter:configuration:completionHandler:` (`showsCursor = NO`).
//! 2. **Off-Space (or SCK fallback)**: dynamic `dlsym` SkyLight `SLSHWCaptureWindowList`
//!    (`(1 << 11) | (1 << 8)`) reading the WindowServer backing store directly.
//! 3. **Fallback**: `CGWindowListCreateImage(CGRectNull, kCGWindowListOptionIncludingWindow, wid,
//!    kCGWindowImageBoundsIgnoreFraming | kCGWindowImageBestResolution)`.
//!
//! Every tier validates non-empty, non-transparent pixels before returning.

#[cfg(target_os = "macos")]
mod imp {
    use crate::capture::{CaptureFormat, CapturedFrame};
    use crate::error::{EngineResult, RemoteEngineError};
    use core_foundation_sys::base::{CFRelease, CFTypeRef};
    use image::RgbaImage;
    use std::ffi::{CStr, c_char, c_void};

    const FABUSHI_SCK_OK: i32 = 0;
    const FABUSHI_SCK_PERMISSION_DENIED: i32 = 1;
    const FABUSHI_SCK_NOT_FOUND: i32 = 3;

    const FABUSHI_FMT_PNG: i32 = 0;
    const FABUSHI_FMT_JPEG: i32 = 1;
    const FABUSHI_FMT_BGRA8: i32 = 2;
    const FABUSHI_FMT_RGBA8: i32 = 3;

    #[repr(C)]
    struct FabushiSckCaptureResultC {
        status: i32,
        width: u32,
        height: u32,
        data: *mut u8,
        data_len: usize,
        error_msg: [c_char; 512],
    }

    unsafe extern "C" {
        fn fabushi_sck_free_buffer(ptr: *mut u8);
        fn fabushi_sck_capture_window(
            window_id: u32,
            format: i32,
            jpeg_quality: u8,
            max_width: u32,
        ) -> FabushiSckCaptureResultC;
        fn fabushi_encode_cgimage_window(
            cg_image_ptr: *const c_void,
            format: i32,
            jpeg_quality: u8,
            max_width: u32,
        ) -> FabushiSckCaptureResultC;
        fn fabushi_cg_capture_window_fallback(
            window_id: u32,
            format: i32,
            jpeg_quality: u8,
            max_width: u32,
        ) -> FabushiSckCaptureResultC;
    }

    struct RawWindowPixels {
        width: u32,
        height: u32,
        data: Vec<u8>,
    }

    fn cstr_array_to_string(buf: &[c_char]) -> String {
        let nul_pos = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if nul_pos == 0 {
            return String::new();
        }
        unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }

    fn consume_capture_result(
        raw: FabushiSckCaptureResultC,
        window_id: u32,
        tier_label: &str,
    ) -> Result<RawWindowPixels, (i32, RemoteEngineError)> {
        let err_msg = cstr_array_to_string(&raw.error_msg);
        if raw.status == FABUSHI_SCK_OK
            && !raw.data.is_null()
            && raw.data_len > 0
            && raw.width > 0
            && raw.height > 0
        {
            let bytes = unsafe { std::slice::from_raw_parts(raw.data, raw.data_len) }.to_vec();
            unsafe { fabushi_sck_free_buffer(raw.data) };
            return Ok(RawWindowPixels {
                width: raw.width,
                height: raw.height,
                data: bytes,
            });
        }
        if !raw.data.is_null() {
            unsafe { fabushi_sck_free_buffer(raw.data) };
        }
        let detail = if err_msg.is_empty() {
            format!("{tier_label} failed for window {window_id} (status={})", raw.status)
        } else {
            format!("{tier_label}: {err_msg}")
        };
        let err = match raw.status {
            FABUSHI_SCK_PERMISSION_DENIED => {
                crate::macos_permissions::clear_sck_live_verified();
                RemoteEngineError::PermissionDenied(detail)
            }
            FABUSHI_SCK_NOT_FOUND => RemoteEngineError::NotFound(detail),
            _ => RemoteEngineError::Other(detail),
        };
        Err((raw.status, err))
    }

    fn capture_tier_sck(
        wid: u32,
        fmt_code: i32,
        jpeg_quality: u8,
        max_width: u32,
    ) -> Result<RawWindowPixels, (i32, RemoteEngineError)> {
        let raw = unsafe { fabushi_sck_capture_window(wid, fmt_code, jpeg_quality, max_width) };
        let res = consume_capture_result(raw, wid, "ScreenCaptureKit");
        if res.is_ok() {
            crate::macos_permissions::mark_sck_live_verified();
        }
        res
    }

    fn capture_tier_skylight(
        wid: u32,
        fmt_code: i32,
        jpeg_quality: u8,
        max_width: u32,
    ) -> Result<RawWindowPixels, (i32, RemoteEngineError)> {
        let Some(cg_img) = crate::input::macos_bg::skylight_hw_capture_window(wid) else {
            return Err((
                FABUSHI_SCK_NOT_FOUND,
                RemoteEngineError::NotFound(format!(
                    "SkyLight SLSHWCaptureWindowList returned no image for window {wid}"
                )),
            ));
        };
        let raw = unsafe { fabushi_encode_cgimage_window(cg_img, fmt_code, jpeg_quality, max_width) };
        unsafe { CFRelease(cg_img as CFTypeRef) };
        consume_capture_result(raw, wid, "SkyLight SLSHWCaptureWindowList")
    }

    fn capture_tier_cg_fallback(
        wid: u32,
        fmt_code: i32,
        jpeg_quality: u8,
        max_width: u32,
    ) -> Result<RawWindowPixels, (i32, RemoteEngineError)> {
        let raw =
            unsafe { fabushi_cg_capture_window_fallback(wid, fmt_code, jpeg_quality, max_width) };
        consume_capture_result(raw, wid, "CGWindowListCreateImage")
    }

    fn capture_window_raw(
        window_id: u64,
        fmt_code: i32,
        jpeg_quality: u8,
        max_width: u32,
    ) -> EngineResult<RawWindowPixels> {
        let wid = u32::try_from(window_id)
            .ok()
            .filter(|&id| id != 0)
            .ok_or_else(|| {
                RemoteEngineError::InvalidArgument(format!("invalid macOS CGWindowID {window_id}"))
            })?;

        if !crate::macos_permissions::preflight_screen_capture_access()
            && !crate::macos_permissions::is_sck_live_verified()
        {
            return Err(RemoteEngineError::PermissionDenied(
                "Screen Recording permission required in System Settings > Privacy & Security"
                    .to_string(),
            ));
        }

        let off_space = is_window_off_active_space(window_id);
        let mut errors: Vec<String> = Vec::with_capacity(3);

        if off_space {
            // Off-Space: read WindowServer backing store directly without switching Spaces.
            match capture_tier_skylight(wid, fmt_code, jpeg_quality, max_width) {
                Ok(pixels) => return Ok(pixels),
                Err((_, err)) => errors.push(err.to_string()),
            }
            match capture_tier_sck(wid, fmt_code, jpeg_quality, max_width) {
                Ok(pixels) => return Ok(pixels),
                Err((FABUSHI_SCK_PERMISSION_DENIED, err)) => return Err(err),
                Err((_, err)) => errors.push(err.to_string()),
            }
            match capture_tier_cg_fallback(wid, fmt_code, jpeg_quality, max_width) {
                Ok(pixels) => return Ok(pixels),
                Err((FABUSHI_SCK_PERMISSION_DENIED, err)) => return Err(err),
                Err((_, err)) => errors.push(err.to_string()),
            }
        } else {
            // On active Space (including occluded windows): ScreenCaptureKit desktop-independent
            // window filter captures cleanly without raising or cropping over covering windows.
            match capture_tier_sck(wid, fmt_code, jpeg_quality, max_width) {
                Ok(pixels) => return Ok(pixels),
                Err((FABUSHI_SCK_PERMISSION_DENIED, err)) => return Err(err),
                Err((_, err)) => errors.push(err.to_string()),
            }
            match capture_tier_skylight(wid, fmt_code, jpeg_quality, max_width) {
                Ok(pixels) => return Ok(pixels),
                Err((_, err)) => errors.push(err.to_string()),
            }
            match capture_tier_cg_fallback(wid, fmt_code, jpeg_quality, max_width) {
                Ok(pixels) => return Ok(pixels),
                Err((FABUSHI_SCK_PERMISSION_DENIED, err)) => return Err(err),
                Err((_, err)) => errors.push(err.to_string()),
            }
        }

        let combined = errors.join("; ");
        if crate::input::macos_bg::describe_window_by_id(wid).is_none() {
            return Err(RemoteEngineError::NotFound(format!(
                "[window_not_found] macOS window {wid} no longer exists ({combined})"
            )));
        }
        Err(RemoteEngineError::Unavailable(format!(
            "[minimized_or_hidden_window] unable to capture macOS window {wid} without desktop crop ({combined})"
        )))
    }

    /// Returns `true` when WindowServer reports `window_id` resides exclusively on a Space
    /// other than the active Space on its display.
    pub fn is_window_off_active_space(window_id: u64) -> bool {
        let Some(wid) = u32::try_from(window_id).ok().filter(|&id| id != 0) else {
            return false;
        };
        crate::input::macos_bg::skylight_window_is_off_active_space(wid)
    }

    /// Captures a single macOS window by `CGWindowID` into a [`CapturedFrame`].
    pub fn capture_window_by_id(
        window_id: u64,
        max_width: Option<u32>,
        format: CaptureFormat,
        seq: u64,
    ) -> EngineResult<CapturedFrame> {
        let (fmt_code, quality, mime) = match format {
            CaptureFormat::Png => (FABUSHI_FMT_PNG, 100u8, "image/png"),
            CaptureFormat::Jpeg { quality } => (FABUSHI_FMT_JPEG, quality.clamp(10, 100), "image/jpeg"),
            CaptureFormat::Bgra8 => (FABUSHI_FMT_BGRA8, 100u8, "application/octet-stream"),
        };
        let pixels = capture_window_raw(window_id, fmt_code, quality, max_width.unwrap_or(0))?;
        let display_id = u32::try_from(window_id)
            .ok()
            .and_then(crate::ax_platform::macos::display_index_for_window_id)
            .unwrap_or(0);
        Ok(CapturedFrame {
            width: pixels.width,
            height: pixels.height,
            mime_type: mime.to_string(),
            data: pixels.data,
            captured_at_ms: chrono::Utc::now().timestamp_millis(),
            display_id,
            seq,
        })
    }

    /// Captures a single macOS window by `CGWindowID` at native backing resolution as straight RGBA8.
    pub fn capture_window_rgba_by_id(window_id: u64) -> EngineResult<RgbaImage> {
        let pixels = capture_window_raw(window_id, FABUSHI_FMT_RGBA8, 100, 0)?;
        let expected = (pixels.width as usize)
            .checked_mul(pixels.height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| {
                RemoteEngineError::Other(format!(
                    "window {window_id} RGBA dimensions overflow ({}x{})",
                    pixels.width, pixels.height
                ))
            })?;
        if pixels.data.len() != expected {
            return Err(RemoteEngineError::Other(format!(
                "window {window_id} RGBA buffer length mismatch: got {}, expected {expected}",
                pixels.data.len()
            )));
        }
        RgbaImage::from_raw(pixels.width, pixels.height, pixels.data).ok_or_else(|| {
            RemoteEngineError::Other(format!(
                "failed to construct RgbaImage ({}x{}) for window {window_id}",
                pixels.width, pixels.height
            ))
        })
    }
}

#[cfg(target_os = "macos")]
pub use imp::{capture_window_by_id, capture_window_rgba_by_id, is_window_off_active_space};
