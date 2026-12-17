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
        fn fabushi_is_self_auxiliary_modal_window(window_id: u32) -> bool;
    }

    pub fn is_self_auxiliary_modal_window(window_id: u64) -> bool {
        let Ok(wid) = u32::try_from(window_id) else {
            return false;
        };
        if wid == 0 {
            return false;
        }
        unsafe { fabushi_is_self_auxiliary_modal_window(wid) }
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

    const FABUSHI_SCK_UNAVAILABLE: i32 = 2;
    const FABUSHI_SCK_NO_NEW_FRAME: i32 = 5;

    #[repr(C)]
    struct FabushiSckStreamPollResultC {
        status: i32,
        seq: u64,
        frame_hash: u64,
        timestamp_ms: i64,
        width: u32,
        height: u32,
        data: *mut u8,
        data_len: usize,
        error_msg: [c_char; 512],
    }

    unsafe extern "C" {
        fn fabushi_sck_window_stream_start(
            window_id: u32,
            target_fps: u32,
            max_dimension: u32,
            out_status: *mut i32,
            err_buf: *mut c_char,
            err_buf_len: usize,
        ) -> u64;
        fn fabushi_sck_window_stream_poll(
            handle_id: u64,
            last_seen_seq: u64,
            format: i32,
            jpeg_quality: u8,
        ) -> FabushiSckStreamPollResultC;
        fn fabushi_sck_window_stream_wait(
            handle_id: u64,
            last_seen_seq: u64,
            timeout_ms: u32,
        ) -> bool;
        fn fabushi_sck_window_stream_update_config(
            handle_id: u64,
            target_fps: u32,
            max_dimension: u32,
        ) -> bool;
        fn fabushi_sck_window_stream_stop(handle_id: u64);
    }

    /// Fresh dirty frame yielded by a persistent macOS `SCStream` single-window session.
    pub struct MacOsStreamFrame {
        pub seq: u64,
        pub frame_hash: u64,
        pub timestamp_ms: i64,
        pub rgba: RgbaImage,
    }

    /// Fresh dirty BGRA8 frame yielded directly by a persistent macOS `SCStream` session
    /// without BGRA->RGBA channel swapping or alpha unpremultiplication.
    pub struct MacOsBgraFrame {
        pub seq: u64,
        pub frame_hash: u64,
        pub timestamp_ms: i64,
        pub width: u32,
        pub height: u32,
        pub bgra: Vec<u8>,
    }

    /// Waits on a persistent `SCStream` handle token `(handle_id, last_seen_seq)` for up to
    /// `timeout_ms` without requiring an active borrow on [`MacOsWindowStreamHandle`].
    pub fn wait_for_stream_handle_frame(
        handle_id: u64,
        last_seen_seq: u64,
        timeout_ms: u32,
    ) -> bool {
        if handle_id == 0 {
            return false;
        }
        unsafe { fabushi_sck_window_stream_wait(handle_id, last_seen_seq, timeout_ms) }
    }

    /// RAII handle to a persistent macOS ScreenCaptureKit `SCStream` single-window session.
    ///
    /// Automatically stops the native `SCStream` on drop so GPU capture resources are never leaked.
    pub struct MacOsWindowStreamHandle {
        handle_id: u64,
        window_id: u64,
        last_seen_seq: u64,
    }

    impl MacOsWindowStreamHandle {
        /// Starts a persistent `SCStream` session bound to `window_id`.
        ///
        /// Fails closed with `PermissionDenied` if Screen Recording permission is missing,
        /// `NotFound` if the window no longer exists, or `Unavailable` if `SCStream` cannot
        /// be activated on this macOS version (allowing clean fallback to `fabushi_sck_capture_window`).
        pub fn start(
            window_id: u64,
            target_fps: u32,
            max_dimension: u32,
        ) -> EngineResult<Self> {
            let wid = u32::try_from(window_id)
                .ok()
                .filter(|&id| id != 0)
                .ok_or_else(|| {
                    RemoteEngineError::InvalidArgument(format!(
                        "invalid macOS CGWindowID {window_id}"
                    ))
                })?;

            if !crate::macos_permissions::preflight_screen_capture_access()
                && !crate::macos_permissions::is_sck_live_verified()
            {
                return Err(RemoteEngineError::PermissionDenied(
                    "Screen Recording permission required in System Settings > Privacy & Security"
                        .to_string(),
                ));
            }

            let mut status: i32 = FABUSHI_SCK_UNAVAILABLE;
            let mut err_buf = [0 as c_char; 512];
            let handle_id = unsafe {
                fabushi_sck_window_stream_start(
                    wid,
                    target_fps.clamp(1, 60),
                    max_dimension.clamp(240, 2560),
                    &mut status,
                    err_buf.as_mut_ptr(),
                    err_buf.len(),
                )
            };
            let err_msg = cstr_array_to_string(&err_buf);
            if status == FABUSHI_SCK_OK && handle_id != 0 {
                crate::macos_permissions::mark_sck_live_verified();
                return Ok(Self {
                    handle_id,
                    window_id,
                    last_seen_seq: 0,
                });
            }

            let detail = if err_msg.is_empty() {
                format!("SCStream start failed for window {wid} (status={status})")
            } else {
                err_msg
            };
            match status {
                FABUSHI_SCK_PERMISSION_DENIED => {
                    crate::macos_permissions::clear_sck_live_verified();
                    Err(RemoteEngineError::PermissionDenied(detail))
                }
                FABUSHI_SCK_NOT_FOUND => Err(RemoteEngineError::NotFound(detail)),
                FABUSHI_SCK_UNAVAILABLE => Err(RemoteEngineError::Unavailable(detail)),
                _ => Err(RemoteEngineError::Other(detail)),
            }
        }

        pub fn window_id(&self) -> u64 {
            self.window_id
        }

        /// Returns the `(handle_id, last_seen_seq)` pair needed to wait on the native condvar
        /// outside any outer Rust session mutex.
        pub fn wait_token(&self) -> Option<(u64, u64)> {
            (self.handle_id != 0).then_some((self.handle_id, self.last_seen_seq))
        }

        /// Blocks up to `timeout_ms` until the persistent `SCStream` pushes a dirty frame newer
        /// than `self.last_seen_seq` (or returns `false` on timeout / stream stop).
        pub fn wait_for_new_frame(&self, timeout_ms: u32) -> bool {
            wait_for_stream_handle_frame(self.handle_id, self.last_seen_seq, timeout_ms)
        }

        /// Polls the latest dirty RGBA8 frame from the persistent `SCStream` without blocking.
        /// Returns `Ok(None)` when the window has not produced a new dirty frame since the last poll.
        pub fn poll_latest_rgba(&mut self) -> EngineResult<Option<MacOsStreamFrame>> {
            if self.handle_id == 0 {
                return Err(RemoteEngineError::Unavailable(
                    "macOS SCStream session is closed".to_string(),
                ));
            }
            let raw = unsafe {
                fabushi_sck_window_stream_poll(
                    self.handle_id,
                    self.last_seen_seq,
                    FABUSHI_FMT_RGBA8,
                    100,
                )
            };
            let err_msg = cstr_array_to_string(&raw.error_msg);

            if raw.status == FABUSHI_SCK_NO_NEW_FRAME {
                if !raw.data.is_null() {
                    unsafe { fabushi_sck_free_buffer(raw.data) };
                }
                return Ok(None);
            }

            if raw.status == FABUSHI_SCK_OK
                && !raw.data.is_null()
                && raw.data_len > 0
                && raw.width > 0
                && raw.height > 0
            {
                let bytes =
                    unsafe { std::slice::from_raw_parts(raw.data, raw.data_len) }.to_vec();
                unsafe { fabushi_sck_free_buffer(raw.data) };
                let expected = (raw.width as usize)
                    .checked_mul(raw.height as usize)
                    .and_then(|n| n.checked_mul(4))
                    .ok_or_else(|| {
                        RemoteEngineError::Other(format!(
                            "SCStream frame dimensions overflow ({}x{})",
                            raw.width, raw.height
                        ))
                    })?;
                if bytes.len() != expected {
                    return Err(RemoteEngineError::Other(format!(
                        "SCStream RGBA buffer mismatch: got {}, expected {expected}",
                        bytes.len()
                    )));
                }
                let rgba = RgbaImage::from_raw(raw.width, raw.height, bytes).ok_or_else(|| {
                    RemoteEngineError::Other(format!(
                        "failed to build RgbaImage ({}x{}) from SCStream",
                        raw.width, raw.height
                    ))
                })?;
                self.last_seen_seq = raw.seq;
                return Ok(Some(MacOsStreamFrame {
                    seq: raw.seq,
                    frame_hash: raw.frame_hash,
                    timestamp_ms: raw.timestamp_ms,
                    rgba,
                }));
            }

            if !raw.data.is_null() {
                unsafe { fabushi_sck_free_buffer(raw.data) };
            }
            let detail = if err_msg.is_empty() {
                format!(
                    "SCStream poll failed for window {} (status={})",
                    self.window_id, raw.status
                )
            } else {
                err_msg
            };
            match raw.status {
                FABUSHI_SCK_PERMISSION_DENIED => {
                    crate::macos_permissions::clear_sck_live_verified();
                    Err(RemoteEngineError::PermissionDenied(detail))
                }
                FABUSHI_SCK_NOT_FOUND => Err(RemoteEngineError::NotFound(detail)),
                FABUSHI_SCK_UNAVAILABLE => Err(RemoteEngineError::Unavailable(detail)),
                _ => Err(RemoteEngineError::Other(detail)),
            }
        }

        /// Polls the latest dirty BGRA8 frame directly from the persistent `SCStream` without
        /// blocking, BGRA->RGBA channel swapping, or alpha unpremultiplication.
        /// Returns `Ok(None)` when the window has not produced a new dirty frame since the last poll.
        pub fn poll_latest_bgra(&mut self) -> EngineResult<Option<MacOsBgraFrame>> {
            if self.handle_id == 0 {
                return Err(RemoteEngineError::Unavailable(
                    "macOS SCStream session is closed".to_string(),
                ));
            }
            let raw = unsafe {
                fabushi_sck_window_stream_poll(
                    self.handle_id,
                    self.last_seen_seq,
                    FABUSHI_FMT_BGRA8,
                    100,
                )
            };
            let err_msg = cstr_array_to_string(&raw.error_msg);

            if raw.status == FABUSHI_SCK_NO_NEW_FRAME {
                if !raw.data.is_null() {
                    unsafe { fabushi_sck_free_buffer(raw.data) };
                }
                return Ok(None);
            }

            if raw.status == FABUSHI_SCK_OK
                && !raw.data.is_null()
                && raw.data_len > 0
                && raw.width > 0
                && raw.height > 0
            {
                let bgra =
                    unsafe { std::slice::from_raw_parts(raw.data, raw.data_len) }.to_vec();
                unsafe { fabushi_sck_free_buffer(raw.data) };
                let expected = (raw.width as usize)
                    .checked_mul(raw.height as usize)
                    .and_then(|n| n.checked_mul(4))
                    .ok_or_else(|| {
                        RemoteEngineError::Other(format!(
                            "SCStream BGRA frame dimensions overflow ({}x{})",
                            raw.width, raw.height
                        ))
                    })?;
                if bgra.len() != expected {
                    return Err(RemoteEngineError::Other(format!(
                        "SCStream BGRA buffer mismatch: got {}, expected {expected}",
                        bgra.len()
                    )));
                }
                self.last_seen_seq = raw.seq;
                return Ok(Some(MacOsBgraFrame {
                    seq: raw.seq,
                    frame_hash: raw.frame_hash,
                    timestamp_ms: raw.timestamp_ms,
                    width: raw.width,
                    height: raw.height,
                    bgra,
                }));
            }

            if !raw.data.is_null() {
                unsafe { fabushi_sck_free_buffer(raw.data) };
            }
            let detail = if err_msg.is_empty() {
                format!(
                    "SCStream BGRA poll failed for window {} (status={})",
                    self.window_id, raw.status
                )
            } else {
                err_msg
            };
            match raw.status {
                FABUSHI_SCK_PERMISSION_DENIED => {
                    crate::macos_permissions::clear_sck_live_verified();
                    Err(RemoteEngineError::PermissionDenied(detail))
                }
                FABUSHI_SCK_NOT_FOUND => Err(RemoteEngineError::NotFound(detail)),
                FABUSHI_SCK_UNAVAILABLE => Err(RemoteEngineError::Unavailable(detail)),
                _ => Err(RemoteEngineError::Other(detail)),
            }
        }

        /// Dynamically updates the active `SCStream` FPS cap and max output dimension.
        pub fn update_config(&self, target_fps: u32, max_dimension: u32) -> bool {
            if self.handle_id == 0 {
                return false;
            }
            unsafe {
                fabushi_sck_window_stream_update_config(
                    self.handle_id,
                    target_fps.clamp(1, 60),
                    max_dimension.clamp(240, 2560),
                )
            }
        }

        /// Explicitly stops the persistent `SCStream` session.
        pub fn stop(&mut self) {
            if self.handle_id != 0 {
                let id = self.handle_id;
                self.handle_id = 0;
                unsafe { fabushi_sck_window_stream_stop(id) };
            }
        }
    }

    impl Drop for MacOsWindowStreamHandle {
        fn drop(&mut self) {
            self.stop();
        }
    }

    /// Captures a macOS window in Private mode with defense-in-depth:
    /// 1. Verifies `identity.is_same_process_alive()` BEFORE and AFTER capture (preventing PID reuse).
    /// 2. Masks any regions outside `allowed_rects` (when non-empty) and inside `sensitive_rects`
    ///    (password fields / Keychain dialogs) to solid opaque black.
    pub fn capture_window_private_masked_rgba(
        window_id: u64,
        identity: &crate::input_arbiter::ProcessIdentity,
        allowed_rects: &[[i32; 4]],
        sensitive_rects: &[[i32; 4]],
    ) -> EngineResult<RgbaImage> {
        if !identity.is_same_process_alive() {
            return Err(RemoteEngineError::Preempted(format!(
                "private-mode target pid={} exited or was reused before capture",
                identity.pid
            )));
        }
        let mut img = capture_window_rgba_by_id(window_id)?;
        if !identity.is_same_process_alive() {
            return Err(RemoteEngineError::Preempted(format!(
                "private-mode target pid={} exited or was reused during capture",
                identity.pid
            )));
        }
        let (w, h) = img.dimensions();
        if !allowed_rects.is_empty() {
            crate::platform_guards::mask_rgba_outside_allowed_rects(
                img.as_mut(),
                w,
                h,
                allowed_rects,
            );
        }
        if !sensitive_rects.is_empty() {
            crate::platform_guards::mask_rgba_sensitive_rects(img.as_mut(), w, h, sensitive_rects);
        }
        Ok(img)
    }
}

/// Applies private-mode foreign-region and sensitive-field black masking to an RGBA screenshot.
pub fn mask_private_window_rgba(
    img: &mut image::RgbaImage,
    allowed_rects: &[[i32; 4]],
    sensitive_rects: &[[i32; 4]],
) {
    let (w, h) = img.dimensions();
    if !allowed_rects.is_empty() {
        crate::platform_guards::mask_rgba_outside_allowed_rects(img.as_mut(), w, h, allowed_rects);
    }
    if !sensitive_rects.is_empty() {
        crate::platform_guards::mask_rgba_sensitive_rects(img.as_mut(), w, h, sensitive_rects);
    }
}

#[cfg(target_os = "macos")]
pub use imp::{
    MacOsBgraFrame, MacOsStreamFrame, MacOsWindowStreamHandle, capture_window_by_id,
    capture_window_private_masked_rgba, capture_window_rgba_by_id, is_self_auxiliary_modal_window,
    is_window_off_active_space, wait_for_stream_handle_frame,
};
