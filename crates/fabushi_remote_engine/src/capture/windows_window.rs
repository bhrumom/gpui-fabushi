#![cfg(target_os = "windows")]

//! Windows native single-window offscreen capture (CUA 2.0 parity).
//!
//! Pipeline order:
//! 1. Switch calling thread temporarily to Per-Monitor V2 DPI awareness so
//!    `GetWindowRect`, `DWMWA_EXTENDED_FRAME_BOUNDS`, `PrintWindow`, and `BitBlt`
//!    all share exact physical pixel coordinates.
//! 2. Reject nonexistent (`[window_not_found]`) and minimized (`[minimized_or_hidden_window]`)
//!    windows honestly rather than returning degenerate black frames.
//! 3. Skip `PrintWindow` on `WS_EX_LAYERED` windows (calling `PrintWindow` on layered
//!    surfaces can crash the host process) and route XAML/UWP/WinUI3 windows directly
//!    to Windows.Graphics.Capture (WGC) first.
//! 4. Standard Win32 / Chromium / Electron / VCL windows use `PrintWindow(PW_RENDERFULLCONTENT)`
//!    sized to `GetWindowRect` and cropped to `DWMWA_EXTENDED_FRAME_BOUNDS` with a 1px inset
//!    to remove invisible drop-shadow margins and Win11 rounded-corner hairlines.
//! 5. If `PrintWindow` returns a mostly-black frame (`>= 99.5%` dark pixels) or the window is
//!    layered/XAML, try WGC (hardware D3D11 -> software WARP), then fall back to desktop
//!    `BitBlt` ONLY when 5-point `WindowFromPoint` confirms the target is unoccluded and
//!    fully on-screen; otherwise fail closed with `[background_occluded]`.

use crate::capture::{CaptureFormat, CapturedFrame, encode_rgba_image};
use crate::error::{EngineResult, RemoteEngineError};
use image::RgbaImage;
use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{
    CloseHandle, HMODULE, HWND, LPARAM, POINT, RECT, RPC_E_CHANGED_MODE,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetDIBits, GetWindowDC,
    HDC, HMONITOR, RGBQUAD, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GWL_EXSTYLE, GetAncestor, GetClassNameW, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, WS_EX_LAYERED, WindowFromPoint,
};
use windows::core::{BOOL, Interface, PWSTR};

const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2u32);
const WGC_FRAME_TIMEOUT: Duration = Duration::from_millis(1500);
const WGC_POLL_INTERVAL: Duration = Duration::from_millis(50);

type Bounds = (i32, i32, i32, i32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameGeometry {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

impl FrameGeometry {
    fn from_bounds((left, top, right, bottom): Bounds) -> Option<Self> {
        let width = right.checked_sub(left)?;
        let height = bottom.checked_sub(top)?;
        (width > 0 && height > 0).then_some(Self {
            left,
            top,
            width,
            height,
        })
    }

    fn cropped(self, dwm_bounds: Option<Bounds>) -> Self {
        let crop = dwm_bounds.and_then(|(left, top, right, bottom)| {
            Self::from_bounds((
                left.checked_add(1)?,
                top.checked_add(1)?,
                right.checked_sub(1)?,
                bottom.checked_sub(1)?,
            ))
        });
        crop.filter(|c| {
            let x = i64::from(c.left) - i64::from(self.left);
            let y = i64::from(c.top) - i64::from(self.top);
            x >= 0
                && y >= 0
                && x + i64::from(c.width) <= i64::from(self.width)
                && y + i64::from(c.height) <= i64::from(self.height)
        })
        .unwrap_or(self)
    }
}

/// Temporarily puts the current thread into Per-Monitor V2 DPI awareness and
/// restores its prior context on drop so caller threads are never mutated permanently.
struct ThreadDpiV2Guard {
    previous: DPI_AWARENESS_CONTEXT,
}

impl ThreadDpiV2Guard {
    fn enter() -> Self {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        Self { previous }
    }
}

impl Drop for ThreadDpiV2Guard {
    fn drop(&mut self) {
        if !self.previous.0.is_null() {
            unsafe {
                let _ = SetThreadDpiAwarenessContext(self.previous);
            }
        }
    }
}

/// Captures a single Windows HWND into an encoded [`CapturedFrame`].
pub fn capture_window_by_id(
    window_id: u64,
    max_width: Option<u32>,
    format: CaptureFormat,
    seq: u64,
) -> EngineResult<CapturedFrame> {
    let mut img = capture_window_rgba_by_id(window_id)?;
    if let Some(mw) = max_width.filter(|&w| w > 0 && w < img.width()) {
        let scale = f64::from(mw) / f64::from(img.width());
        let dst_w = mw.max(1);
        let dst_h = (f64::from(img.height()) * scale).round().max(1.0) as u32;
        img = image::imageops::resize(&img, dst_w, dst_h, image::imageops::FilterType::Triangle);
    }
    encode_rgba_image(img, format, 0, seq)
}

/// Captures a single Windows HWND as an unobstructed [`RgbaImage`].
pub fn capture_window_rgba_by_id(window_id: u64) -> EngineResult<RgbaImage> {
    if window_id == 0 {
        return Err(RemoteEngineError::NotFound(
            "[window_not_found] window_id 0 is not a valid HWND".to_string(),
        ));
    }
    let _dpi_guard = ThreadDpiV2Guard::enter();
    let hwnd = HWND(window_id as usize as *mut c_void);

    if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
        return Err(RemoteEngineError::NotFound(format!(
            "[window_not_found] window 0x{window_id:x} no longer exists"
        )));
    }
    if unsafe { IsIconic(hwnd).as_bool() } {
        return Err(RemoteEngineError::Unavailable(format!(
            "[minimized_or_hidden_window] cannot capture minimized window 0x{window_id:x}: \
             iconic windows have no rendered surface; use UIA accessibility tree or restore the window"
        )));
    }

    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
    let is_layered = (ex_style & WS_EX_LAYERED.0) != 0;

    // 1. WS_EX_LAYERED windows MUST skip PrintWindow (causes host process crashes).
    // 2. XAML/UWP/WinUI3 surfaces render via DirectComposition and return black under PrintWindow.
    if is_layered || is_xaml_host_hwnd(hwnd) {
        if let Ok((bgra, w, h)) = capture_via_wgc_with_warp_fallback(hwnd) {
            return bgra_to_rgba_image(&bgra, w, h);
        }
        return capture_via_unoccluded_bitblt(hwnd, window_id);
    }

    // 3. Standard Win32 / Chromium / Electron / VCL: PrintWindow(PW_RENDERFULLCONTENT)
    //    sized to GetWindowRect and cropped to DWMWA_EXTENDED_FRAME_BOUNDS (1px inset).
    match capture_via_print_window(hwnd) {
        Ok((bgra, w, h)) if !is_mostly_black_bgra(&bgra) => bgra_to_rgba_image(&bgra, w, h),
        Ok(_) => {
            // PrintWindow returned an all-black surface (DirectComposition / GPU-only).
            if let Ok((bgra, w, h)) = capture_via_wgc_with_warp_fallback(hwnd) {
                return bgra_to_rgba_image(&bgra, w, h);
            }
            capture_via_unoccluded_bitblt(hwnd, window_id)
        }
        Err(pw_err) => {
            if let Ok((bgra, w, h)) = capture_via_wgc_with_warp_fallback(hwnd) {
                return bgra_to_rgba_image(&bgra, w, h);
            }
            capture_via_unoccluded_bitblt(hwnd, window_id).map_err(|blt_err| {
                if blt_err.to_string().contains("[background_occluded]") {
                    blt_err
                } else {
                    RemoteEngineError::Unavailable(format!(
                        "Windows window capture failed for 0x{window_id:x} (PrintWindow: {pw_err}; BitBlt fallback: {blt_err})"
                    ))
                }
            })
        }
    }
}

fn bgra_to_rgba_image(bgra: &[u8], width: u32, height: u32) -> EngineResult<RgbaImage> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| RemoteEngineError::Other("captured frame dimensions overflow".to_string()))?;
    if width == 0 || height == 0 || bgra.len() != expected {
        return Err(RemoteEngineError::Other(format!(
            "invalid captured BGRA buffer length {} for {}x{}",
            bgra.len(),
            width,
            height
        )));
    }
    let mut rgba = vec![0u8; expected];
    for (src, dst) in bgra.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }
    RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| RemoteEngineError::Other("failed to construct RgbaImage".to_string()))
}

fn is_mostly_black_bgra(bgra: &[u8]) -> bool {
    if bgra.len() < 16 {
        return true;
    }
    let pixel_count = bgra.len() / 4;
    if pixel_count == 0 {
        return true;
    }
    let stride = (pixel_count / 1024).max(1);
    let mut sampled = 0usize;
    let mut black = 0usize;
    for i in (0..pixel_count).step_by(stride) {
        let off = i * 4;
        if bgra[off] == 0 && bgra[off + 1] == 0 && bgra[off + 2] == 0 {
            black += 1;
        }
        sampled += 1;
    }
    sampled > 0 && (black * 200) >= (sampled * 199)
}

fn window_geometry(hwnd: HWND) -> EngineResult<(FrameGeometry, Option<Bounds>)> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.map_err(|e| {
        RemoteEngineError::Unavailable(format!("GetWindowRect failed: {e}"))
    })?;
    let geometry = FrameGeometry::from_bounds((rect.left, rect.top, rect.right, rect.bottom))
        .ok_or_else(|| {
            RemoteEngineError::Unavailable(
                "[minimized_or_hidden_window] window has zero or invalid bounds".to_string(),
            )
        })?;
    let mut dwm = RECT::default();
    let dwm_bounds = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut dwm as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .ok()
    .map(|()| (dwm.left, dwm.top, dwm.right, dwm.bottom));
    Ok((geometry, dwm_bounds))
}

fn crop_bgra_frame(
    pixels: &[u8],
    src_w: u32,
    src_h: u32,
    source: FrameGeometry,
    target: FrameGeometry,
) -> Option<(Vec<u8>, u32, u32)> {
    if source.width as u32 != src_w
        || source.height as u32 != src_h
        || pixels.len() != (src_w as usize) * (src_h as usize) * 4
    {
        return None;
    }
    if target == source {
        return Some((pixels.to_vec(), src_w, src_h));
    }
    let off_x = usize::try_from(target.left.checked_sub(source.left)?).ok()?;
    let off_y = usize::try_from(target.top.checked_sub(source.top)?).ok()?;
    let crop_w = usize::try_from(target.width).ok()?;
    let crop_h = usize::try_from(target.height).ok()?;
    if off_x + crop_w > src_w as usize || off_y + crop_h > src_h as usize {
        return None;
    }
    let stride_full = (src_w as usize) * 4;
    let stride_crop = crop_w * 4;
    let mut cropped = vec![0u8; stride_crop * crop_h];
    for row in 0..crop_h {
        let src_start = (off_y + row) * stride_full + off_x * 4;
        let dst_start = row * stride_crop;
        cropped[dst_start..dst_start + stride_crop]
            .copy_from_slice(&pixels[src_start..src_start + stride_crop]);
    }
    Some((cropped, crop_w as u32, crop_h as u32))
}

fn capture_via_print_window(hwnd: HWND) -> EngineResult<(Vec<u8>, u32, u32)> {
    let (geometry, dwm_bounds) = window_geometry(hwnd)?;
    let w = geometry.width;
    let h = geometry.height;

    let screen_dc = unsafe { GetWindowDC(Some(hwnd)) };
    if screen_dc.is_invalid() {
        return Err(RemoteEngineError::Unavailable(
            "GetWindowDC returned an invalid device context".to_string(),
        ));
    }
    let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
    if mem_dc.is_invalid() {
        unsafe {
            ReleaseDC(Some(hwnd), screen_dc);
        }
        return Err(RemoteEngineError::Unavailable(
            "CreateCompatibleDC failed for PrintWindow".to_string(),
        ));
    }
    let bitmap = unsafe { CreateCompatibleBitmap(screen_dc, w, h) };
    if bitmap.is_invalid() {
        unsafe {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(Some(hwnd), screen_dc);
        }
        return Err(RemoteEngineError::Unavailable(
            "CreateCompatibleBitmap failed for PrintWindow".to_string(),
        ));
    }
    let old_bitmap = unsafe { SelectObject(mem_dc, bitmap.into()) };
    if old_bitmap.is_invalid() {
        unsafe {
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(mem_dc);
            ReleaseDC(Some(hwnd), screen_dc);
        }
        return Err(RemoteEngineError::Unavailable(
            "SelectObject failed for PrintWindow".to_string(),
        ));
    }

    let pw_ok = unsafe { PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT).as_bool() };

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: (w * h * 4) as u32,
            ..Default::default()
        },
        bmiColors: [RGBQUAD::default(); 1],
    };
    let mut pixels = vec![0u8; (w as usize) * (h as usize) * 4];
    let copied_lines = unsafe {
        SelectObject(mem_dc, old_bitmap);
        GetDIBits(
            mem_dc,
            bitmap,
            0,
            h as u32,
            Some(pixels.as_mut_ptr() as *mut c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    unsafe {
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem_dc);
        ReleaseDC(Some(hwnd), screen_dc);
    }

    if !pw_ok {
        return Err(RemoteEngineError::Unavailable(
            "PrintWindow(PW_RENDERFULLCONTENT) returned FALSE".to_string(),
        ));
    }
    if copied_lines != h {
        return Err(RemoteEngineError::Unavailable(format!(
            "GetDIBits copied {copied_lines} of {h} scanlines"
        )));
    }

    let cropped_geo = geometry.cropped(dwm_bounds);
    if let Some((cropped, cw, ch)) =
        crop_bgra_frame(&pixels, w as u32, h as u32, geometry, cropped_geo)
    {
        Ok((cropped, cw, ch))
    } else {
        Ok((pixels, w as u32, h as u32))
    }
}

fn capture_via_wgc_with_warp_fallback(hwnd: HWND) -> EngineResult<(Vec<u8>, u32, u32)> {
    let ensure_com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if ensure_com.is_err() && ensure_com != RPC_E_CHANGED_MODE {
        return Err(RemoteEngineError::Unavailable(format!(
            "COM init for WGC failed: {:?}",
            ensure_com
        )));
    }

    let normalize = |(bgra, w, h): (Vec<u8>, u32, u32)| -> EngineResult<(Vec<u8>, u32, u32)> {
        if w == 0 || h == 0 || bgra.len() != (w as usize) * (h as usize) * 4 {
            return Err(RemoteEngineError::Unavailable(
                "WGC returned invalid frame dimensions".to_string(),
            ));
        }
        if bgra
            .chunks_exact(4)
            .all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0)
        {
            return Err(RemoteEngineError::Unavailable(
                "WGC returned an entirely black frame".to_string(),
            ));
        }
        let (window_geo, dwm_bounds) = window_geometry(hwnd)?;
        let source = if window_geo.width as u32 == w && window_geo.height as u32 == h {
            window_geo
        } else if let Some(dwm_geo) = dwm_bounds
            .and_then(FrameGeometry::from_bounds)
            .filter(|g| g.width as u32 == w && g.height as u32 == h)
        {
            dwm_geo
        } else {
            return Ok((bgra, w, h));
        };
        let cropped_geo = source.cropped(dwm_bounds);
        if let Some((cropped, cw, ch)) = crop_bgra_frame(&bgra, w, h, source, cropped_geo) {
            if cropped
                .chunks_exact(4)
                .all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0)
            {
                return Err(RemoteEngineError::Unavailable(
                    "cropped WGC frame is entirely black".to_string(),
                ));
            }
            Ok((cropped, cw, ch))
        } else {
            Ok((bgra, w, h))
        }
    };

    capture_via_wgc(hwnd, D3D_DRIVER_TYPE_HARDWARE)
        .and_then(&normalize)
        .or_else(|_| capture_via_wgc(hwnd, D3D_DRIVER_TYPE_WARP).and_then(&normalize))
}

fn capture_via_wgc(hwnd: HWND, driver_type: D3D_DRIVER_TYPE) -> EngineResult<(Vec<u8>, u32, u32)> {
    let mut d3d_device: Option<ID3D11Device> = None;
    let mut d3d_context: Option<ID3D11DeviceContext> = None;
    unsafe {
        D3D11CreateDevice(
            None,
            driver_type,
            HMODULE(std::ptr::null_mut()),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut d3d_device),
            None,
            Some(&mut d3d_context),
        )
    }
    .map_err(|e| RemoteEngineError::Unavailable(format!("D3D11CreateDevice failed: {e}")))?;
    let d3d_device = d3d_device
        .ok_or_else(|| RemoteEngineError::Unavailable("D3D11CreateDevice returned None".into()))?;
    let d3d_context = d3d_context.ok_or_else(|| {
        RemoteEngineError::Unavailable("D3D11CreateDevice returned no context".into())
    })?;

    let dxgi_device: IDXGIDevice = d3d_device
        .cast()
        .map_err(|e| RemoteEngineError::Unavailable(format!("IDXGIDevice cast failed: {e}")))?;
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }.map_err(|e| {
        RemoteEngineError::Unavailable(format!("CreateDirect3D11DeviceFromDXGIDevice failed: {e}"))
    })?;
    let direct3d_device: IDirect3DDevice = inspectable.cast().map_err(|e| {
        RemoteEngineError::Unavailable(format!("IDirect3DDevice cast failed: {e}"))
    })?;

    let interop_factory: IGraphicsCaptureItemInterop =
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(
            |e| {
                RemoteEngineError::Unavailable(format!(
                    "IGraphicsCaptureItemInterop factory failed: {e}"
                ))
            },
        )?;
    let item: GraphicsCaptureItem = unsafe { interop_factory.CreateForWindow(hwnd) }.map_err(|e| {
        RemoteEngineError::Unavailable(format!("WGC CreateForWindow failed: {e}"))
    })?;
    let item_size = item
        .Size()
        .map_err(|e| RemoteEngineError::Unavailable(format!("WGC item Size failed: {e}")))?;
    if item_size.Width <= 0 || item_size.Height <= 0 {
        return Err(RemoteEngineError::Unavailable(
            "[minimized_or_hidden_window] WGC item has empty dimensions".to_string(),
        ));
    }

    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &direct3d_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        item_size,
    )
    .map_err(|e| RemoteEngineError::Unavailable(format!("WGC CreateFreeThreaded failed: {e}")))?;
    let session = pool.CreateCaptureSession(&item).map_err(|e| {
        RemoteEngineError::Unavailable(format!("WGC CreateCaptureSession failed: {e}"))
    })?;
    let _ = session.SetIsBorderRequired(false);
    let _ = session.SetIsCursorCaptureEnabled(false);
    session
        .StartCapture()
        .map_err(|e| RemoteEngineError::Unavailable(format!("WGC StartCapture failed: {e}")))?;

    let deadline = Instant::now() + WGC_FRAME_TIMEOUT;
    let mut frame_opt = None;
    while Instant::now() < deadline {
        if let Ok(frame) = pool.TryGetNextFrame() {
            frame_opt = Some(frame);
            break;
        }
        std::thread::sleep(WGC_POLL_INTERVAL);
    }
    let Some(frame) = frame_opt else {
        let _ = session.Close();
        let _ = pool.Close();
        return Err(RemoteEngineError::Timeout(
            "WGC TryGetNextFrame timed out waiting for composed frame".to_string(),
        ));
    };

    let surface = frame
        .Surface()
        .map_err(|e| RemoteEngineError::Unavailable(format!("WGC frame.Surface failed: {e}")))?;
    let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|e| {
        RemoteEngineError::Unavailable(format!("IDirect3DDxgiInterfaceAccess cast failed: {e}"))
    })?;
    let frame_texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(|e| {
        RemoteEngineError::Unavailable(format!("WGC GetInterface(ID3D11Texture2D) failed: {e}"))
    })?;

    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { frame_texture.GetDesc(&mut desc) };
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    desc.MiscFlags = 0;

    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe { d3d_device.CreateTexture2D(&desc, None, Some(&mut staging)) }.map_err(|e| {
        RemoteEngineError::Unavailable(format!("WGC CreateTexture2D(staging) failed: {e}"))
    })?;
    let staging = staging.ok_or_else(|| {
        RemoteEngineError::Unavailable("WGC CreateTexture2D returned None".to_string())
    })?;

    unsafe { d3d_context.CopyResource(&staging, &frame_texture) };

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { d3d_context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.map_err(|e| {
        RemoteEngineError::Unavailable(format!("WGC Map(staging) failed: {e}"))
    })?;

    let width = desc.Width as usize;
    let height = desc.Height as usize;
    let stride = mapped.RowPitch as usize;
    let mut bgra = vec![0u8; width * height * 4];
    let src_base = mapped.pData as *const u8;
    for row in 0..height {
        unsafe {
            std::ptr::copy_nonoverlapping(
                src_base.add(row * stride),
                bgra.as_mut_ptr().add(row * width * 4),
                width * 4,
            );
        }
    }
    unsafe { d3d_context.Unmap(&staging, 0) };
    let _ = session.Close();
    let _ = pool.Close();

    Ok((bgra, desc.Width, desc.Height))
}

/// 5-point `WindowFromPoint` occlusion probe (4 corners inset 2px + center).
/// Returns `true` when >= 2 of 5 points belong to another root window.
fn target_is_obscured(target: HWND) -> bool {
    if target.0.is_null() {
        return true;
    }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(target, &mut rect) }.is_err() {
        return true;
    }
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    if w <= 4 || h <= 4 {
        return true;
    }
    let pts: [(i32, i32); 5] = [
        (rect.left + 2, rect.top + 2),
        (rect.right - 3, rect.top + 2),
        (rect.left + 2, rect.bottom - 3),
        (rect.right - 3, rect.bottom - 3),
        ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2),
    ];
    let target_root = unsafe { GetAncestor(target, GA_ROOT) };
    let mut covered_samples = 0usize;
    for (x, y) in pts {
        let owner = unsafe { WindowFromPoint(POINT { x, y }) };
        if owner.0.is_null() {
            continue;
        }
        let owner_root = unsafe { GetAncestor(owner, GA_ROOT) };
        if owner_root != target_root {
            covered_samples += 1;
        }
    }
    covered_samples >= 2
}

fn monitor_bounds() -> Vec<Bounds> {
    unsafe extern "system" fn collect(
        _monitor: HMONITOR,
        _hdc: HDC,
        rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let bounds = unsafe { &mut *(data.0 as *mut Vec<Bounds>) };
        if let Some(r) = unsafe { rect.as_ref() } {
            bounds.push((r.left, r.top, r.right, r.bottom));
        }
        BOOL(1)
    }

    let mut bounds = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut bounds as *mut Vec<Bounds> as isize),
        );
    }
    bounds
}

fn monitors_cover(target: Bounds, monitors: &[Bounds]) -> bool {
    let (left, top, right, bottom) = target;
    if left >= right || top >= bottom {
        return false;
    }
    let clipped: Vec<Bounds> = monitors
        .iter()
        .map(|&(l, t, r, b)| (l.max(left), t.max(top), r.min(right), b.min(bottom)))
        .filter(|&(l, t, r, b)| l < r && t < b)
        .collect();
    let collect_edges = |pick: fn(&Bounds) -> [i32; 2], low: i32, high: i32| {
        let mut edges: Vec<i32> = clipped.iter().flat_map(pick).collect();
        edges.extend([low, high]);
        edges.sort_unstable();
        edges.dedup();
        edges
    };
    let xs = collect_edges(|r| [r.0, r.2], left, right);
    let ys = collect_edges(|r| [r.1, r.3], top, bottom);
    xs.windows(2).all(|x| {
        ys.windows(2).all(|y| {
            clipped
                .iter()
                .any(|&(l, t, r, b)| l <= x[0] && x[1] <= r && t <= y[0] && y[1] <= b)
        })
    })
}

fn capture_via_unoccluded_bitblt(hwnd: HWND, window_id: u64) -> EngineResult<RgbaImage> {
    if target_is_obscured(hwnd) {
        return Err(RemoteEngineError::Unavailable(format!(
            "[background_occluded] cannot capture covered window 0x{window_id:x}: \
             PrintWindow/WGC returned no usable offscreen frame and desktop BitBlt would return \
             covering-window pixels; use UIA accessibility inspection or bring window forward"
        )));
    }
    let (geometry, dwm_bounds) = window_geometry(hwnd)?;
    let cropped = geometry.cropped(dwm_bounds);
    let target_rect = (
        cropped.left,
        cropped.top,
        cropped.left + cropped.width,
        cropped.top + cropped.height,
    );
    if !monitors_cover(target_rect, &monitor_bounds()) {
        return Err(RemoteEngineError::Unavailable(format!(
            "[background_occluded] window 0x{window_id:x} is partly off-screen and WGC/PrintWindow failed"
        )));
    }

    let w = cropped.width;
    let h = cropped.height;
    let screen_dc = unsafe { GetDC(None) };
    if screen_dc.is_invalid() {
        return Err(RemoteEngineError::Unavailable(
            "GetDC(NULL) returned invalid desktop DC".to_string(),
        ));
    }
    let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
    if mem_dc.is_invalid() {
        unsafe {
            ReleaseDC(None, screen_dc);
        }
        return Err(RemoteEngineError::Unavailable(
            "CreateCompatibleDC failed for BitBlt fallback".to_string(),
        ));
    }
    let bitmap = unsafe { CreateCompatibleBitmap(screen_dc, w, h) };
    if bitmap.is_invalid() {
        unsafe {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
        }
        return Err(RemoteEngineError::Unavailable(
            "CreateCompatibleBitmap failed for BitBlt fallback".to_string(),
        ));
    }
    let old_bitmap = unsafe { SelectObject(mem_dc, bitmap.into()) };
    if old_bitmap.is_invalid() {
        unsafe {
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
        }
        return Err(RemoteEngineError::Unavailable(
            "SelectObject failed for BitBlt fallback".to_string(),
        ));
    }

    let blt_res = unsafe {
        BitBlt(
            mem_dc,
            0,
            0,
            w,
            h,
            Some(screen_dc),
            cropped.left,
            cropped.top,
            SRCCOPY,
        )
    };
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: (w * h * 4) as u32,
            ..Default::default()
        },
        bmiColors: [RGBQUAD::default(); 1],
    };
    let mut pixels = vec![0u8; (w as usize) * (h as usize) * 4];
    let copied = unsafe {
        SelectObject(mem_dc, old_bitmap);
        GetDIBits(
            mem_dc,
            bitmap,
            0,
            h as u32,
            Some(pixels.as_mut_ptr() as *mut c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    unsafe {
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
    }

    if let Err(err) = blt_res {
        return Err(RemoteEngineError::Unavailable(format!(
            "desktop BitBlt failed: {err}"
        )));
    }
    if copied != h {
        return Err(RemoteEngineError::Unavailable(format!(
            "desktop BitBlt GetDIBits copied {copied} of {h} scanlines"
        )));
    }
    bgra_to_rgba_image(&pixels, w as u32, h as u32)
}

fn is_xaml_host_hwnd(hwnd: HWND) -> bool {
    let mut cls_buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut cls_buf) };
    if n > 0 {
        let cls = String::from_utf16_lossy(&cls_buf[..n as usize]);
        if matches!(
            cls.as_str(),
            "ApplicationFrameWindow"
                | "WinUIDesktopWin32WindowClass"
                | "Windows.UI.Core.CoreWindow"
                | "Microsoft.UI.Content.DesktopChildSiteBridge"
        ) {
            return true;
        }
    }

    let mut pid = 0u32;
    let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if tid == 0 || pid == 0 {
        return false;
    }
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return false;
    };
    let mut path_buf = [0u16; 1024];
    let mut len = path_buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(path_buf.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok();
    unsafe {
        let _ = CloseHandle(handle);
    }
    if !ok || len == 0 {
        return false;
    }
    let full = String::from_utf16_lossy(&path_buf[..len as usize]).to_ascii_lowercase();
    if crate::platform_guards::is_application_frame_host_image(&full) {
        return true;
    }
    let exe = full.rsplit(['\\', '/']).next().unwrap_or("");
    matches!(
        exe,
        "calculatorapp.exe" | "calc.exe" | "photos.exe" | "systemsettings.exe"
    ) || (exe == "notepad.exe"
        && (full.contains("\\windowsapps\\") || full.contains("/windowsapps/")))
}

/// Honestly probes whether Windows.Graphics.Capture (`IGraphicsCaptureItemInterop::CreateForWindow`)
/// is available in the current Windows runtime.
pub fn probe_wgc_window_stream_available() -> bool {
    let ensure_com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if ensure_com.is_err() && ensure_com != RPC_E_CHANGED_MODE {
        return false;
    }
    windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().is_ok()
}

/// Captures a single Windows HWND preferring Windows.Graphics.Capture (`CreateForWindow`)
/// for smooth single-window streaming, cleanly falling back to `capture_window_rgba_by_id`
/// (`PrintWindow` / unoccluded `BitBlt`) while preserving honest refusal errors.
pub fn capture_window_wgc_first_rgba(window_id: u64) -> EngineResult<RgbaImage> {
    if window_id == 0 {
        return Err(RemoteEngineError::NotFound(
            "[window_not_found] window_id 0 is not a valid HWND".to_string(),
        ));
    }
    let _dpi_guard = ThreadDpiV2Guard::enter();
    let hwnd = HWND(window_id as usize as *mut c_void);
    if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
        return Err(RemoteEngineError::NotFound(format!(
            "[window_not_found] window 0x{window_id:x} no longer exists"
        )));
    }
    if unsafe { IsIconic(hwnd).as_bool() } {
        return Err(RemoteEngineError::Unavailable(format!(
            "[minimized_or_hidden_window] cannot stream minimized window 0x{window_id:x}"
        )));
    }
    if let Ok((bgra, w, h)) = capture_via_wgc_with_warp_fallback(hwnd) {
        return bgra_to_rgba_image(&bgra, w, h);
    }
    capture_window_rgba_by_id(window_id)
}
