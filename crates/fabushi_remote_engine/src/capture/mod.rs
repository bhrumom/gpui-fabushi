#[cfg(target_os = "macos")]
pub mod macos_window;
#[cfg(target_os = "windows")]
pub mod windows_window;
#[cfg(target_os = "linux")]
pub mod linux_window;
pub mod point_capture;
pub mod window_stream;

pub use point_capture::{PointCaptureBundle, PointCaptureRequest, capture_point_and_chat_bundle};

/// Returns `true` when `window_id` belongs to an auxiliary native OS modal dialog owned by
/// the current process (such as macOS `NSOpenPanel` / `NSSavePanel` / attached modal sheets)
/// that does NOT render Fabushi's own UI or CUA floating preview and is therefore safe to
/// capture without mirror recursion.
pub fn is_self_auxiliary_modal_window(window_id: u64) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_window::is_self_auxiliary_modal_window(window_id)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window_id;
        false
    }
}

use crate::codec::{
    compute_dirty_rects, compute_frame_hash, AbrController, AbrDecision, NetworkMetricsSample,
};
use crate::error::{EngineResult, RemoteEngineError};
use crate::input::effective_logical_dimensions;
use crate::is_headless_test_env;
use gpui_telegram_proto::remote_control_contracts::{
    DisplayInfoDto, RemoteCursorDto, RemoteSessionTelemetryDto, RemoteStreamFrameDto,
    RemoteStreamSettingsDto,
};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use parking_lot::RwLock;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureFormat {
    Jpeg { quality: u8 },
    Png,
    Bgra8,
}

impl Default for CaptureFormat {
    fn default() -> Self {
        Self::Jpeg { quality: 82 }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub mime_type: String,
    pub data: Vec<u8>,
    pub captured_at_ms: i64,
    pub display_id: u32,
    pub seq: u64,
}

impl CapturedFrame {
    pub fn to_base64(&self) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(&self.data)
    }

    pub fn to_data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime_type, self.to_base64())
    }
}

/// Parameters controlling a single adaptive remote desktop frame capture (`CaptureFrame`).
#[derive(Debug, Clone, Default)]
pub struct AdaptiveCaptureRequest {
    pub display_id: Option<u32>,
    pub quality: Option<u8>,
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    pub include_cursor: bool,
    pub last_frame_hash: Option<u64>,
    pub format: Option<String>,
}

pub trait ScreenCaptureBackend: Send + Sync {
    fn list_displays(&self) -> EngineResult<Vec<DisplayInfoDto>>;
    fn capture_display(&self, display_index: u32, format: CaptureFormat) -> EngineResult<CapturedFrame>;

    /// Optional fast RGBA8 capture path enabling pre-encode dirty-frame hashing, dirty rects,
    /// and aspect-preserving downscaling without extra decode passes.
    fn capture_rgba(&self, _display_index: u32) -> EngineResult<Option<RgbaImage>> {
        Ok(None)
    }

    /// Optional GPU-scaled capture path (used by macOS ScreenCaptureKit).
    fn capture_display_scaled(
        &self,
        display_index: u32,
        format: CaptureFormat,
        _max_width: Option<u32>,
        _max_height: Option<u32>,
        _include_cursor: bool,
    ) -> EngineResult<CapturedFrame> {
        self.capture_display(display_index, format)
    }

    /// Optional backend-provided single-window RGBA capture (used by headless/mock tests and
    /// custom backends overriding OS single-window capture).
    fn capture_window_rgba(&self, _window_id: u64) -> EngineResult<Option<RgbaImage>> {
        Ok(None)
    }

    /// Captures the current OS cursor normalized against `display`'s logical bounds when supported.
    fn capture_cursor(&self, _display: &DisplayInfoDto) -> Option<RemoteCursorDto> {
        None
    }
}

pub(crate) fn encode_rgba_image(
    img: RgbaImage,
    format: CaptureFormat,
    display_id: u32,
    seq: u64,
) -> EngineResult<CapturedFrame> {
    let width = img.width();
    let height = img.height();
    let (mime_type, data) = match format {
        CaptureFormat::Bgra8 => {
            let mut bgra = img.into_raw();
            for px in bgra.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            ("application/octet-stream".to_string(), bgra)
        }
        CaptureFormat::Png => {
            let mut buf = Cursor::new(Vec::new());
            DynamicImage::ImageRgba8(img)
                .write_to(&mut buf, ImageFormat::Png)
                .map_err(|e| RemoteEngineError::Other(format!("PNG encode error: {e}")))?;
            ("image/png".to_string(), buf.into_inner())
        }
        CaptureFormat::Jpeg { quality } => {
            let mut buf = Cursor::new(Vec::new());
            let rgb = DynamicImage::ImageRgba8(img).to_rgb8();
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
                &mut buf,
                quality.clamp(10, 100),
            );
            encoder
                .encode_image(&rgb)
                .map_err(|e| RemoteEngineError::Other(format!("JPEG encode error: {e}")))?;
            ("image/jpeg".to_string(), buf.into_inner())
        }
    };
    Ok(CapturedFrame {
        width,
        height,
        mime_type,
        data,
        captured_at_ms: chrono::Utc::now().timestamp_millis(),
        display_id,
        seq,
    })
}

pub(crate) fn downscale_rgba_if_needed(
    img: RgbaImage,
    max_width: Option<u32>,
    max_height: Option<u32>,
) -> RgbaImage {
    let src_w = img.width();
    let src_h = img.height();
    if src_w == 0 || src_h == 0 {
        return img;
    }
    let mut scale = 1.0f64;
    if let Some(mw) = max_width.filter(|&w| w > 0 && w < src_w) {
        scale = scale.min(f64::from(mw) / f64::from(src_w));
    }
    if let Some(mh) = max_height.filter(|&h| h > 0 && h < src_h) {
        scale = scale.min(f64::from(mh) / f64::from(src_h));
    }
    if scale >= 0.999 {
        return img;
    }
    let dst_w = (f64::from(src_w) * scale).round().max(1.0) as u32;
    let dst_h = (f64::from(src_h) * scale).round().max(1.0) as u32;
    image::imageops::resize(&img, dst_w, dst_h, image::imageops::FilterType::Triangle)
}

#[derive(Debug)]
pub struct HeadlessMockCaptureBackend {
    seq: AtomicU64,
    pattern_seed: AtomicU32,
}

impl Default for HeadlessMockCaptureBackend {
    fn default() -> Self {
        Self {
            seq: AtomicU64::new(0),
            pattern_seed: AtomicU32::new(0),
        }
    }
}

impl HeadlessMockCaptureBackend {
    /// Changes the synthetic framebuffer pattern (used by tests verifying dirty-rect / hash updates).
    pub fn bump_pattern(&self) {
        self.pattern_seed.fetch_add(1, Ordering::SeqCst);
    }

    fn build_mock_rgba(&self) -> RgbaImage {
        let seed = self.pattern_seed.load(Ordering::SeqCst);
        let mut img = RgbaImage::from_pixel(320, 180, Rgba([30, 107, 255, 255]));
        if seed > 0 {
            let accent = Rgba([
                ((seed.wrapping_mul(53)) & 0xff) as u8,
                ((seed.wrapping_mul(97)) & 0xff) as u8,
                200,
                255,
            ]);
            for y in 0..32u32 {
                for x in 0..32u32 {
                    img.put_pixel(x, y, accent);
                }
            }
        }
        img
    }
}

impl ScreenCaptureBackend for HeadlessMockCaptureBackend {
    fn list_displays(&self) -> EngineResult<Vec<DisplayInfoDto>> {
        Ok(vec![
            DisplayInfoDto {
                display_id: 0,
                name: "Fabushi Headless Primary".to_string(),
                width: 1920,
                height: 1080,
                scale_factor_x100: 200,
                is_primary: true,
                is_virtual: false,
                refresh_hz: 60,
                origin_x: 0,
                origin_y: 0,
                logical_width: 960,
                logical_height: 540,
                native_display_id: 1,
            },
            DisplayInfoDto {
                display_id: 1,
                name: "Fabushi Headless Secondary".to_string(),
                width: 2560,
                height: 1440,
                scale_factor_x100: 100,
                is_primary: false,
                is_virtual: true,
                refresh_hz: 120,
                origin_x: 960,
                origin_y: 0,
                logical_width: 2560,
                logical_height: 1440,
                native_display_id: 2,
            },
        ])
    }

    fn capture_display(&self, display_index: u32, format: CaptureFormat) -> EngineResult<CapturedFrame> {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let img = self.build_mock_rgba();
        encode_rgba_image(img, format, display_index, seq)
    }

    fn capture_rgba(&self, _display_index: u32) -> EngineResult<Option<RgbaImage>> {
        Ok(Some(self.build_mock_rgba()))
    }

    fn capture_window_rgba(&self, window_id: u64) -> EngineResult<Option<RgbaImage>> {
        let mut img = self.build_mock_rgba();
        // Stamp a deterministic per-window marker in the top-left 8x8 tile so tests can
        // distinguish single-window captures from full-display captures.
        let r = ((window_id.wrapping_mul(37)) & 0xff) as u8;
        let g = ((window_id.wrapping_mul(73)) & 0xff) as u8;
        let b = ((window_id.wrapping_mul(131)) & 0xff) as u8;
        for y in 0..8u32 {
            for x in 0..8u32 {
                img.put_pixel(x, y, Rgba([r, g, b, 255]));
            }
        }
        Ok(Some(img))
    }

    fn capture_cursor(&self, _display: &DisplayInfoDto) -> Option<RemoteCursorDto> {
        Some(RemoteCursorDto {
            nx: 0.5,
            ny: 0.5,
            visible: true,
            shape: "arrow".to_string(),
            hotspot_x: 0,
            hotspot_y: 0,
        })
    }
}

#[cfg(target_os = "macos")]
mod macos_capture {
    use super::*;
    use core_foundation::base::TCFType;
    use core_foundation::data::CFData;
    use core_foundation::string::CFString;
    use core_foundation_sys::base::{kCFAllocatorDefault, CFRelease, CFTypeRef};
    use core_foundation_sys::data::{CFDataCreateMutable, CFDataRef, CFMutableDataRef};
    use core_foundation_sys::dictionary::CFDictionaryRef;
    use core_foundation_sys::string::CFStringRef;
    use core_graphics::display::CGDisplay;
    use core_graphics::event::CGEvent;
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use foreign_types::ForeignType;
    use std::ffi::c_void;
    use std::ptr;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
    }

    #[link(name = "ImageIO", kind = "framework")]
    unsafe extern "C" {
        fn CGImageDestinationCreateWithData(
            data: CFMutableDataRef,
            type_identifier: CFStringRef,
            count: usize,
            options: CFDictionaryRef,
        ) -> *mut c_void;
        fn CGImageDestinationAddImage(
            destination: *mut c_void,
            image: *mut c_void,
            properties: CFDictionaryRef,
        );
        fn CGImageDestinationFinalize(destination: *mut c_void) -> u8;
    }

    pub struct MacOsCaptureBackend {
        seq: AtomicU64,
    }

    impl MacOsCaptureBackend {
        pub fn new() -> Self {
            Self {
                seq: AtomicU64::new(0),
            }
        }
    }

    impl ScreenCaptureBackend for MacOsCaptureBackend {
        fn list_displays(&self) -> EngineResult<Vec<DisplayInfoDto>> {
            let ids = CGDisplay::active_displays().map_err(|err| {
                RemoteEngineError::Other(format!("CGDisplay::active_displays failed: {err:?}"))
            })?;
            let main_id = CGDisplay::main().id;
            let mut out = Vec::with_capacity(ids.len());
            for (idx, id) in ids.into_iter().enumerate() {
                let d = CGDisplay::new(id);
                let bounds = d.bounds();
                let origin_x = bounds.origin.x.round() as i32;
                let origin_y = bounds.origin.y.round() as i32;
                let logical_w = (bounds.size.width.round() as u32).max(1);
                let logical_h = (bounds.size.height.round() as u32).max(1);
                let mode = d.display_mode();
                let (px_w, px_h, refresh_hz) = match mode {
                    Some(m) => {
                        let pw = (m.pixel_width() as u32).max(d.pixels_wide() as u32).max(1);
                        let ph = (m.pixel_height() as u32).max(d.pixels_high() as u32).max(1);
                        let hz = (m.refresh_rate().round() as u32).max(60);
                        (pw, ph, hz)
                    }
                    None => (
                        (d.pixels_wide() as u32).max(1),
                        (d.pixels_high() as u32).max(1),
                        60,
                    ),
                };
                let scale_x100 =
                    ((f64::from(px_w) / f64::from(logical_w)) * 100.0).round() as u32;
                out.push(DisplayInfoDto {
                    display_id: idx as u32,
                    name: if id == main_id {
                        format!("Primary Display ({id})")
                    } else {
                        format!("Display {idx} ({id})")
                    },
                    width: px_w,
                    height: px_h,
                    scale_factor_x100: scale_x100.max(100),
                    is_primary: id == main_id,
                    is_virtual: false,
                    refresh_hz,
                    origin_x,
                    origin_y,
                    logical_width: logical_w,
                    logical_height: logical_h,
                    native_display_id: id,
                });
            }
            Ok(out)
        }

        fn capture_display(
            &self,
            display_index: u32,
            format: CaptureFormat,
        ) -> EngineResult<CapturedFrame> {
            self.capture_display_scaled(display_index, format, Some(2560), None, true)
        }

        fn capture_display_scaled(
            &self,
            display_index: u32,
            format: CaptureFormat,
            max_width: Option<u32>,
            max_height: Option<u32>,
            include_cursor: bool,
        ) -> EngineResult<CapturedFrame> {
            let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
            let ids = CGDisplay::active_displays().map_err(|err| {
                RemoteEngineError::Other(format!("CGDisplay::active_displays failed: {err:?}"))
            })?;
            let id = *ids.get(display_index as usize).ok_or_else(|| {
                RemoteEngineError::NotFound(format!("display index {display_index} not found"))
            })?;

            // Gate on non-prompting TCC preflight BEFORE touching ScreenCaptureKit / CoreGraphics!
            if !crate::macos_permissions::preflight_screen_capture_access()
                && !crate::macos_permissions::is_sck_live_verified()
            {
                return Err(RemoteEngineError::PermissionDenied(
                    "Screen Recording permission required in System Settings > Privacy & Security"
                        .to_string(),
                ));
            }

            // Primary path on macOS 14.0+: native ScreenCaptureKit (`SCShareableContent` + `SCScreenshotManager`).
            match crate::macos_permissions::sck_capture_display_ex(
                id,
                display_index,
                format,
                seq,
                max_width,
                max_height,
                include_cursor,
            ) {
                Ok(frame) => return Ok(frame),
                Err((code, err))
                    if code == crate::macos_permissions::STATUS_PERMISSION_DENIED
                        || code == crate::macos_permissions::STATUS_NOT_FOUND =>
                {
                    return Err(err);
                }
                Err((code, _err)) if code == crate::macos_permissions::STATUS_UNAVAILABLE => {}
                Err((_code, sck_err)) => {
                    if !unsafe { CGPreflightScreenCaptureAccess() } {
                        return Err(RemoteEngineError::PermissionDenied(format!(
                            "Screen Recording permission required in System Settings > Privacy & Security ({sck_err})"
                        )));
                    }
                    if matches!(format, CaptureFormat::Jpeg { .. } | CaptureFormat::Png) {
                        if let Some(frame) = Self::capture_via_cg_display(id, display_index, format, seq) {
                            return Ok(frame);
                        }
                    }
                    return capture_via_xcap(display_index, format, seq).map_err(|xcap_err| {
                        RemoteEngineError::Other(format!(
                            "ScreenCaptureKit failed ({sck_err}); legacy capture fallback failed ({xcap_err})"
                        ))
                    });
                }
            }

            if !unsafe { CGPreflightScreenCaptureAccess() } {
                return Err(RemoteEngineError::PermissionDenied(
                    "Screen Recording permission required in System Settings > Privacy & Security"
                        .to_string(),
                ));
            }

            if matches!(format, CaptureFormat::Jpeg { .. } | CaptureFormat::Png) {
                if let Some(frame) = Self::capture_via_cg_display(id, display_index, format, seq) {
                    return Ok(frame);
                }
            }

            capture_via_xcap(display_index, format, seq)
        }

        fn capture_cursor(&self, display: &DisplayInfoDto) -> Option<RemoteCursorDto> {
            let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok()?;
            let loc = CGEvent::new(source).ok()?.location();
            let (lw, lh) = effective_logical_dimensions(display);
            let nx = ((loc.x - f64::from(display.origin_x)) / f64::from(lw.max(1))) as f32;
            let ny = ((loc.y - f64::from(display.origin_y)) / f64::from(lh.max(1))) as f32;
            let visible = (0.0..=1.0).contains(&nx) && (0.0..=1.0).contains(&ny);
            Some(RemoteCursorDto {
                nx: nx.clamp(0.0, 1.0),
                ny: ny.clamp(0.0, 1.0),
                visible,
                shape: "arrow".to_string(),
                hotspot_x: 0,
                hotspot_y: 0,
            })
        }
    }

    impl MacOsCaptureBackend {
        fn capture_via_cg_display(
            id: u32,
            display_index: u32,
            format: CaptureFormat,
            seq: u64,
        ) -> Option<CapturedFrame> {
            let image = CGDisplay::new(id).image()?;
            let width = image.width() as u32;
            let height = image.height() as u32;
            let data_ref = unsafe { CFDataCreateMutable(kCFAllocatorDefault, 0) };
            if data_ref.is_null() {
                return None;
            }
            let (uti, mime) = match format {
                CaptureFormat::Png => ("public.png", "image/png"),
                _ => ("public.jpeg", "image/jpeg"),
            };
            let uti_cf = CFString::new(uti);
            let dest = unsafe {
                CGImageDestinationCreateWithData(
                    data_ref,
                    uti_cf.as_concrete_TypeRef(),
                    1,
                    ptr::null(),
                )
            };
            if dest.is_null() {
                unsafe { CFRelease(data_ref as CFTypeRef) };
                return None;
            }
            unsafe {
                CGImageDestinationAddImage(dest, image.as_ptr() as *mut c_void, ptr::null());
            }
            let finalized = unsafe { CGImageDestinationFinalize(dest) };
            unsafe { CFRelease(dest as CFTypeRef) };
            if finalized == 0 {
                unsafe { CFRelease(data_ref as CFTypeRef) };
                return None;
            }
            let cf_data = unsafe { CFData::wrap_under_create_rule(data_ref as CFDataRef) };
            if cf_data.is_empty() {
                return None;
            }
            Some(CapturedFrame {
                width,
                height,
                mime_type: mime.to_string(),
                data: cf_data.bytes().to_vec(),
                captured_at_ms: chrono::Utc::now().timestamp_millis(),
                display_id: display_index,
                seq,
            })
        }
    }
}

fn capture_rgba_via_xcap(display_index: u32) -> EngineResult<RgbaImage> {
    let monitors = xcap::Monitor::all()
        .map_err(|e| RemoteEngineError::Other(format!("xcap monitor enumeration failed: {e}")))?;
    let monitor = monitors.get(display_index as usize).ok_or_else(|| {
        RemoteEngineError::NotFound(format!("display index {display_index} not found"))
    })?;
    monitor
        .capture_image()
        .map_err(|e| RemoteEngineError::Other(format!("xcap capture_image failed: {e}")))
}

fn capture_via_xcap(
    display_index: u32,
    format: CaptureFormat,
    seq: u64,
) -> EngineResult<CapturedFrame> {
    let img = capture_rgba_via_xcap(display_index)?;
    encode_rgba_image(img, format, display_index, seq)
}

#[cfg(not(target_os = "macos"))]
struct XcapCaptureBackend {
    seq: AtomicU64,
}

#[cfg(not(target_os = "macos"))]
impl XcapCaptureBackend {
    fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl ScreenCaptureBackend for XcapCaptureBackend {
    fn list_displays(&self) -> EngineResult<Vec<DisplayInfoDto>> {
        let monitors = xcap::Monitor::all()
            .map_err(|e| RemoteEngineError::Other(format!("xcap monitor enumeration failed: {e}")))?;
        let mut out = Vec::with_capacity(monitors.len());
        for (idx, m) in monitors.iter().enumerate() {
            let name = m.name().unwrap_or_else(|_| format!("Display {idx}"));
            let width = m.width().unwrap_or(1920).max(1);
            let height = m.height().unwrap_or(1080).max(1);
            let origin_x = m.x().unwrap_or(0);
            let origin_y = m.y().unwrap_or(0);
            let scale_f = m.scale_factor().unwrap_or(1.0).max(1.0);
            let scale_x100 = (scale_f * 100.0).round() as u32;
            let logical_width = ((width as f32) / scale_f).round().max(1.0) as u32;
            let logical_height = ((height as f32) / scale_f).round().max(1.0) as u32;
            let native_display_id = m.id().unwrap_or(idx as u32);
            let is_primary = m.is_primary().unwrap_or(idx == 0);
            let freq = m.frequency().unwrap_or(60.0).round() as u32;
            out.push(DisplayInfoDto {
                display_id: idx as u32,
                name,
                width,
                height,
                scale_factor_x100: scale_x100.max(100),
                is_primary,
                is_virtual: false,
                refresh_hz: freq.max(30),
                origin_x,
                origin_y,
                logical_width,
                logical_height,
                native_display_id,
            });
        }
        Ok(out)
    }

    fn capture_display(&self, display_index: u32, format: CaptureFormat) -> EngineResult<CapturedFrame> {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        capture_via_xcap(display_index, format, seq)
    }

    fn capture_rgba(&self, display_index: u32) -> EngineResult<Option<RgbaImage>> {
        capture_rgba_via_xcap(display_index).map(Some)
    }
}

struct CachedRgbaFrame {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

pub struct ScreenCaptureEngine {
    backend: Arc<dyn ScreenCaptureBackend>,
    cache: RwLock<HashMap<u32, CapturedFrame>>,
    last_rgba: RwLock<HashMap<u32, CachedRgbaFrame>>,
    abr: RwLock<AbrController>,
    adaptive_seq: AtomicU64,
}

impl Default for ScreenCaptureEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenCaptureEngine {
    pub fn new() -> Self {
        if is_headless_test_env() {
            return Self::with_backend(Arc::new(HeadlessMockCaptureBackend::default()));
        }
        #[cfg(target_os = "macos")]
        {
            Self::with_backend(Arc::new(macos_capture::MacOsCaptureBackend::new()))
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::with_backend(Arc::new(XcapCaptureBackend::new()))
        }
    }

    pub fn with_backend(backend: Arc<dyn ScreenCaptureBackend>) -> Self {
        Self {
            backend,
            cache: RwLock::new(HashMap::new()),
            last_rgba: RwLock::new(HashMap::new()),
            abr: RwLock::new(AbrController::new(RemoteStreamSettingsDto::default())),
            adaptive_seq: AtomicU64::new(0),
        }
    }

    pub fn headless() -> Self {
        Self::with_backend(Arc::new(HeadlessMockCaptureBackend::default()))
    }

    pub fn list_displays(&self) -> EngineResult<Vec<DisplayInfoDto>> {
        self.backend.list_displays()
    }

    pub(crate) fn backend_ref(&self) -> &Arc<dyn ScreenCaptureBackend> {
        &self.backend
    }

    /// Updates active stream settings (e.g. from `RemoteComputerOp::SetStreamConfig`) so
    /// subsequent `capture_adaptive_frame` calls adapt JPEG quality, max scale, and target FPS.
    pub fn set_stream_settings(&self, settings: RemoteStreamSettingsDto) -> AbrDecision {
        self.abr.write().update_settings(settings)
    }

    pub fn stream_settings(&self) -> RemoteStreamSettingsDto {
        self.abr.read().settings().clone()
    }

    pub fn observe_network_metrics(&self, sample: NetworkMetricsSample) -> AbrDecision {
        self.abr.write().observe(sample)
    }

    pub fn telemetry_snapshot(
        &self,
        session_id: &str,
        rtt_ms: u32,
        packet_loss_pct: f32,
        decode_ms: u32,
        relay_mode: &str,
    ) -> RemoteSessionTelemetryDto {
        self.abr
            .read()
            .telemetry_snapshot(session_id, rtt_ms, packet_loss_pct, decode_ms, relay_mode)
    }

    pub fn capture_screen(
        &self,
        display_index: u32,
        format: CaptureFormat,
    ) -> EngineResult<CapturedFrame> {
        let frame = self.backend.capture_display(display_index, format)?;
        self.cache.write().insert(display_index, frame.clone());
        Ok(frame)
    }

    /// Captures a display frame scaled to fit within `(max_width, max_height)` (ideal for
    /// multimodal VLM vision inspection without oversized 5K PNG payloads).
    pub fn capture_screen_scaled(
        &self,
        display_index: u32,
        format: CaptureFormat,
        max_width: Option<u32>,
        max_height: Option<u32>,
    ) -> EngineResult<CapturedFrame> {
        if let Some(rgba) = self.backend.capture_rgba(display_index)? {
            let scaled = downscale_rgba_if_needed(rgba, max_width, max_height);
            let seq = self.adaptive_seq.fetch_add(1, Ordering::Relaxed) + 1;
            let frame = encode_rgba_image(scaled, format, display_index, seq)?;
            self.cache.write().insert(display_index, frame.clone());
            return Ok(frame);
        }
        let frame = self.backend.capture_display_scaled(
            display_index,
            format,
            max_width,
            max_height,
            true,
        )?;
        self.cache.write().insert(display_index, frame.clone());
        Ok(frame)
    }

    /// Captures a screenshot cropped to the logical window `bounds = [x, y, w, h]` on
    /// `display_index`, accounting for Retina / HiDPI scaling and display `(origin_x, origin_y)`.
    /// Falls back cleanly to a scaled full-display capture when `bounds` is empty or outside display.
    pub fn capture_window_region(
        &self,
        display_index: u32,
        bounds: [i32; 4],
        max_width: Option<u32>,
        format: CaptureFormat,
    ) -> EngineResult<CapturedFrame> {
        let [bx, by, bw, bh] = bounds;
        if bw <= 0 || bh <= 0 {
            return self.capture_screen_scaled(display_index, format, max_width, None);
        }

        let rgba = match self.backend.capture_rgba(display_index)? {
            Some(img) => img,
            None => {
                let raw = self.backend.capture_display(display_index, CaptureFormat::Png)?;
                image::load_from_memory(&raw.data)
                    .map_err(|e| RemoteEngineError::Other(format!("capture decode error: {e}")))?
                    .to_rgba8()
            }
        };

        let img_w = rgba.width();
        let img_h = rgba.height();
        if img_w == 0 || img_h == 0 {
            return self.capture_screen_scaled(display_index, format, max_width, None);
        }

        let displays = self.list_displays().unwrap_or_default();
        let display_info = displays
            .iter()
            .find(|d| d.display_id == display_index)
            .or_else(|| displays.first())
            .cloned();
        let (origin_x, origin_y, logical_w, logical_h) = match display_info {
            Some(d) => {
                let (lw, lh) = effective_logical_dimensions(&d);
                (d.origin_x, d.origin_y, lw.max(1), lh.max(1))
            }
            None => (0, 0, img_w.max(1), img_h.max(1)),
        };

        let scale_x = f64::from(img_w) / f64::from(logical_w);
        let scale_y = f64::from(img_h) / f64::from(logical_h);

        let rel_x = f64::from(bx.saturating_sub(origin_x));
        let rel_y = f64::from(by.saturating_sub(origin_y));
        let px0 = (rel_x * scale_x).floor().max(0.0) as u32;
        let py0 = (rel_y * scale_y).floor().max(0.0) as u32;
        let px1 = ((rel_x + f64::from(bw)) * scale_x)
            .ceil()
            .clamp(0.0, f64::from(img_w)) as u32;
        let py1 = ((rel_y + f64::from(bh)) * scale_y)
            .ceil()
            .clamp(0.0, f64::from(img_h)) as u32;

        let crop_w = px1.saturating_sub(px0);
        let crop_h = py1.saturating_sub(py0);
        let cropped = if crop_w >= 8 && crop_h >= 8 && px0 < img_w && py0 < img_h {
            image::imageops::crop_imm(&rgba, px0, py0, crop_w, crop_h).to_image()
        } else {
            rgba
        };
        let final_img = downscale_rgba_if_needed(cropped, max_width, None);
        let seq = self.adaptive_seq.fetch_add(1, Ordering::Relaxed) + 1;
        encode_rgba_image(final_img, format, display_index, seq)
    }

    /// Captures a single window directly by OS `window_id` (ScreenCaptureKit / SkyLight on macOS,
    /// `PrintWindow` / WGC on Windows, X11 MIT-SHM / `XGetImage` on Linux) so occluded or
    /// off-Space background windows return crisp, unobstructed frames without raising or stealing
    /// focus.
    ///
    /// Never silently returns an occluded desktop crop when the OS driver reports an honest
    /// single-window refusal (`minimized_or_hidden_window`, `background_occluded`, etc.).
    pub fn capture_window_by_id(
        &self,
        window_id: u64,
        display_index: u32,
        fallback_bounds: Option<[i32; 4]>,
        max_width: Option<u32>,
        format: CaptureFormat,
    ) -> EngineResult<CapturedFrame> {
        if let Some(rgba) = self.backend.capture_window_rgba(window_id)? {
            let final_img = downscale_rgba_if_needed(rgba, max_width, None);
            let seq = self.adaptive_seq.fetch_add(1, Ordering::Relaxed) + 1;
            return encode_rgba_image(final_img, format, display_index, seq);
        }

        if is_headless_test_env() {
            if let Some(bounds) = fallback_bounds.filter(|b| b[2] > 0 && b[3] > 0) {
                return self.capture_window_region(display_index, bounds, max_width, format);
            }
            return self.capture_screen_scaled(display_index, format, max_width, None);
        }

        let seq = self.adaptive_seq.fetch_add(1, Ordering::Relaxed) + 1;

        #[cfg(target_os = "macos")]
        {
            let _ = fallback_bounds;
            let mut frame = macos_window::capture_window_by_id(window_id, max_width, format, seq)?;
            frame.display_id = display_index;
            return Ok(frame);
        }

        #[cfg(target_os = "windows")]
        {
            let _ = fallback_bounds;
            let mut frame =
                windows_window::capture_window_by_id(window_id, max_width, format, seq)?;
            frame.display_id = display_index;
            return Ok(frame);
        }

        #[cfg(target_os = "linux")]
        {
            match linux_window::capture_window_by_id(window_id, max_width, format, seq) {
                Ok(mut frame) => {
                    frame.display_id = display_index;
                    return Ok(frame);
                }
                Err(RemoteEngineError::Unavailable(msg))
                    if !is_honest_window_capture_refusal(&msg) =>
                {
                    if let Some(bounds) = fallback_bounds.filter(|b| b[2] > 0 && b[3] > 0) {
                        return self.capture_window_region(
                            display_index,
                            bounds,
                            max_width,
                            format,
                        );
                    }
                    return Err(RemoteEngineError::Unavailable(msg));
                }
                Err(err) => return Err(err),
            }
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = seq;
            if let Some(bounds) = fallback_bounds.filter(|b| b[2] > 0 && b[3] > 0) {
                return self.capture_window_region(display_index, bounds, max_width, format);
            }
            Err(RemoteEngineError::Unavailable(format!(
                "single-window capture for window_id={window_id} is unsupported on {}",
                std::env::consts::OS
            )))
        }
    }

    /// Captures a single window directly by `window_id` and crops a window-local sub-rectangle
    /// `crop_bounds = [x, y, width, height]` (used for `zoom` inspection).
    ///
    /// When `window_bounds` is supplied, `crop_bounds` is interpreted in window-local logical
    /// coordinates and mapped cleanly onto the captured backing pixel dimensions.
    pub fn capture_window_crop(
        &self,
        window_id: u64,
        display_index: u32,
        window_bounds: Option<[i32; 4]>,
        crop_bounds: [i32; 4],
        max_width: Option<u32>,
        format: CaptureFormat,
    ) -> EngineResult<CapturedFrame> {
        let [cx, cy, cw, ch] = crop_bounds;
        if cw <= 0 || ch <= 0 {
            return Err(RemoteEngineError::InvalidArgument(
                "crop_bounds width and height must be positive".to_string(),
            ));
        }

        let rgba = self.capture_window_rgba_for_crop(window_id, display_index, window_bounds)?;
        let img_w = rgba.width();
        let img_h = rgba.height();
        if img_w == 0 || img_h == 0 {
            return Err(RemoteEngineError::Other(format!(
                "single-window capture for window_id={window_id} produced an empty image"
            )));
        }

        let (scale_x, scale_y) = match window_bounds {
            Some([_, _, ww, wh]) if ww > 0 && wh > 0 => {
                (f64::from(img_w) / f64::from(ww), f64::from(img_h) / f64::from(wh))
            }
            _ => (1.0, 1.0),
        };

        let px0 = (f64::from(cx.max(0)) * scale_x)
            .floor()
            .clamp(0.0, f64::from(img_w.saturating_sub(1))) as u32;
        let py0 = (f64::from(cy.max(0)) * scale_y)
            .floor()
            .clamp(0.0, f64::from(img_h.saturating_sub(1))) as u32;
        let raw_w = (f64::from(cw) * scale_x).ceil().max(1.0) as u32;
        let raw_h = (f64::from(ch) * scale_y).ceil().max(1.0) as u32;
        let crop_w = raw_w.min(img_w.saturating_sub(px0)).max(1);
        let crop_h = raw_h.min(img_h.saturating_sub(py0)).max(1);

        let cropped = image::imageops::crop_imm(&rgba, px0, py0, crop_w, crop_h).to_image();
        let final_img = downscale_rgba_if_needed(cropped, max_width, None);
        let seq = self.adaptive_seq.fetch_add(1, Ordering::Relaxed) + 1;
        encode_rgba_image(final_img, format, display_index, seq)
    }

    fn capture_window_rgba_for_crop(
        &self,
        window_id: u64,
        display_index: u32,
        fallback_bounds: Option<[i32; 4]>,
    ) -> EngineResult<RgbaImage> {
        if let Some(rgba) = self.backend.capture_window_rgba(window_id)? {
            return Ok(rgba);
        }
        if is_headless_test_env() {
            if let Some(rgba) = self.backend.capture_rgba(display_index)? {
                return Ok(rgba);
            }
            let frame = self.capture_window_by_id(
                window_id,
                display_index,
                fallback_bounds,
                None,
                CaptureFormat::Png,
            )?;
            return image::load_from_memory(&frame.data)
                .map(|img| img.to_rgba8())
                .map_err(|e| RemoteEngineError::Other(format!("window capture decode error: {e}")));
        }

        #[cfg(target_os = "macos")]
        {
            let _ = (display_index, fallback_bounds);
            return macos_window::capture_window_rgba_by_id(window_id);
        }

        #[cfg(target_os = "windows")]
        {
            let _ = (display_index, fallback_bounds);
            return windows_window::capture_window_rgba_by_id(window_id);
        }

        #[cfg(target_os = "linux")]
        {
            match linux_window::capture_window_rgba_by_id(window_id) {
                Ok(rgba) => return Ok(rgba),
                Err(RemoteEngineError::Unavailable(msg))
                    if !is_honest_window_capture_refusal(&msg) =>
                {
                    if let Some(bounds) = fallback_bounds.filter(|b| b[2] > 0 && b[3] > 0) {
                        let region = self.capture_window_region(
                            display_index,
                            bounds,
                            None,
                            CaptureFormat::Png,
                        )?;
                        return image::load_from_memory(&region.data)
                            .map(|img| img.to_rgba8())
                            .map_err(|e| {
                                RemoteEngineError::Other(format!(
                                    "window region decode error: {e}"
                                ))
                            });
                    }
                    return Err(RemoteEngineError::Unavailable(msg));
                }
                Err(err) => return Err(err),
            }
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let frame = self.capture_window_by_id(
                window_id,
                display_index,
                fallback_bounds,
                None,
                CaptureFormat::Png,
            )?;
            image::load_from_memory(&frame.data)
                .map(|img| img.to_rgba8())
                .map_err(|e| RemoteEngineError::Other(format!("window capture decode error: {e}")))
        }
    }

    /// Captures an adaptive remote stream frame with dirty-frame hash skip (`unchanged: true`),
    /// aspect-preserving resolution downscaling, dirty tile rects, cursor metadata, and ABR tracking.
    pub fn capture_adaptive_frame(
        &self,
        req: &AdaptiveCaptureRequest,
    ) -> EngineResult<RemoteStreamFrameDto> {
        let t0 = Instant::now();
        let display_id = req.display_id.unwrap_or_else(|| self.abr.read().settings().display_index);
        let displays = self.list_displays().unwrap_or_default();
        let display_info = displays
            .iter()
            .find(|d| d.display_id == display_id)
            .or_else(|| displays.first())
            .cloned()
            .unwrap_or(DisplayInfoDto {
                display_id,
                width: 1920,
                height: 1080,
                logical_width: 1920,
                logical_height: 1080,
                scale_factor_x100: 100,
                ..Default::default()
            });
        let (logical_w, logical_h) = effective_logical_dimensions(&display_info);
        let cursor = if req.include_cursor {
            self.backend.capture_cursor(&display_info)
        } else {
            None
        };

        let (abr_quality, abr_max_w, abr_max_h) = {
            let abr = self.abr.read();
            let (mw, mh) = abr.recommended_max_dimensions();
            (abr.recommended_jpeg_quality(), mw, mh)
        };
        let quality = req.quality.unwrap_or(abr_quality).clamp(20, 95);
        let max_width = req.max_width.or(abr_max_w);
        let max_height = req.max_height.or(abr_max_h);
        let want_png = req
            .format
            .as_deref()
            .map(|f| f.eq_ignore_ascii_case("png"))
            .unwrap_or(false);
        let format = if want_png {
            CaptureFormat::Png
        } else {
            CaptureFormat::Jpeg { quality }
        };
        let codec_label = if want_png { "png" } else { "jpeg" };
        let seq = self.adaptive_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let timestamp_ms = chrono::Utc::now().timestamp_millis();

        // Fast RGBA path (Headless / Linux / Windows xcap): hash raw pixels BEFORE encoding!
        if let Some(raw_img) = self.backend.capture_rgba(display_id)? {
            let scaled = downscale_rgba_if_needed(raw_img, max_width, max_height);
            let width = scaled.width();
            let height = scaled.height();
            let frame_hash = compute_frame_hash(scaled.as_raw());
            if req.last_frame_hash == Some(frame_hash) {
                let encode_ms = t0.elapsed().as_millis() as u32;
                self.abr
                    .write()
                    .record_frame_encoded(0, encode_ms, true, width, height, codec_label);
                return Ok(RemoteStreamFrameDto {
                    seq,
                    timestamp_ms,
                    display_id,
                    width,
                    height,
                    logical_width: logical_w,
                    logical_height: logical_h,
                    codec: codec_label.to_string(),
                    unchanged: true,
                    frame_hash,
                    encode_ms,
                    data_b64: String::new(),
                    dirty_rects: Vec::new(),
                    cursor,
                });
            }

            let dirty_rects = {
                let prev = self.last_rgba.read();
                match prev.get(&display_id) {
                    Some(prev_frame) if prev_frame.width == width && prev_frame.height == height => {
                        compute_dirty_rects(&prev_frame.rgba, scaled.as_raw(), width, height, 64)
                    }
                    _ => Vec::new(),
                }
            };
            let raw_copy = scaled.as_raw().clone();
            let encoded = encode_rgba_image(scaled, format, display_id, seq)?;
            let encode_ms = t0.elapsed().as_millis() as u32;
            let raw_len = encoded.data.len();
            let data_b64 = encoded.to_base64();
            self.last_rgba.write().insert(
                display_id,
                CachedRgbaFrame {
                    width,
                    height,
                    rgba: raw_copy,
                },
            );
            self.cache.write().insert(display_id, encoded);
            self.abr
                .write()
                .record_frame_encoded(raw_len, encode_ms, false, width, height, codec_label);

            return Ok(RemoteStreamFrameDto {
                seq,
                timestamp_ms,
                display_id,
                width,
                height,
                logical_width: logical_w,
                logical_height: logical_h,
                codec: codec_label.to_string(),
                unchanged: false,
                frame_hash,
                encode_ms,
                data_b64,
                dirty_rects,
                cursor,
            });
        }

        // GPU-encoded capture path (macOS ScreenCaptureKit -> ImageIO JPEG/PNG).
        let captured = self.backend.capture_display_scaled(
            display_id,
            format,
            max_width,
            max_height,
            req.include_cursor,
        )?;
        let frame_hash = compute_frame_hash(&captured.data);
        let encode_ms = t0.elapsed().as_millis() as u32;
        if req.last_frame_hash == Some(frame_hash) {
            self.abr.write().record_frame_encoded(
                0,
                encode_ms,
                true,
                captured.width,
                captured.height,
                codec_label,
            );
            return Ok(RemoteStreamFrameDto {
                seq,
                timestamp_ms,
                display_id,
                width: captured.width,
                height: captured.height,
                logical_width: logical_w,
                logical_height: logical_h,
                codec: codec_label.to_string(),
                unchanged: true,
                frame_hash,
                encode_ms,
                data_b64: String::new(),
                dirty_rects: Vec::new(),
                cursor,
            });
        }
        let raw_len = captured.data.len();
        let data_b64 = captured.to_base64();
        let width = captured.width;
        let height = captured.height;
        self.cache.write().insert(display_id, captured);
        self.abr
            .write()
            .record_frame_encoded(raw_len, encode_ms, false, width, height, codec_label);
        Ok(RemoteStreamFrameDto {
            seq,
            timestamp_ms,
            display_id,
            width,
            height,
            logical_width: logical_w,
            logical_height: logical_h,
            codec: codec_label.to_string(),
            unchanged: false,
            frame_hash,
            encode_ms,
            data_b64,
            dirty_rects: Vec::new(),
            cursor,
        })
    }

    pub fn cached_latest_frame(&self, display_index: u32, max_age_ms: i64) -> Option<CapturedFrame> {
        let now = chrono::Utc::now().timestamp_millis();
        self.cache
            .read()
            .get(&display_index)
            .filter(|f| now.saturating_sub(f.captured_at_ms) <= max_age_ms)
            .cloned()
    }

    pub fn capture_or_cached(
        &self,
        display_index: u32,
        max_age_ms: i64,
        format: CaptureFormat,
    ) -> EngineResult<CapturedFrame> {
        if let Some(frame) = self.cached_latest_frame(display_index, max_age_ms) {
            return Ok(frame);
        }
        self.capture_screen(display_index, format)
    }

    pub fn invalidate_cache(&self) {
        self.cache.write().clear();
        self.last_rgba.write().clear();
    }
}

/// Returns `true` when an error message represents an honest single-window capture refusal
/// (such as a minimized window or an occluded window) that MUST NOT be masked by silently
/// returning a desktop-cropped screenshot showing another covering window.
pub fn is_honest_window_capture_refusal(msg: &str) -> bool {
    let low = msg.to_ascii_lowercase();
    low.contains("minimized_or_hidden_window")
        || low.contains("background_occluded")
        || low.contains("background_unavailable")
        || low.contains("window_not_found")
        || low.contains("off_space")
        || low.contains("screen_locked")
}
