//! Native non-activating, click-through transparent Agent cursor overlay manager.
//!
//! Renders a virtual Agent cursor + halo + click ripple over visible local desktop windows:
//! - **macOS**: borderless transparent AppKit `NSWindow` with `ignoresMouseEvents = YES` and
//!   `NSFloatingWindowLevel` via Objective-C FFI (`native/macos_screen_capture.m`).
//! - **Windows**: layered click-through `WS_POPUP` window with
//!   `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`
//!   blitted with per-pixel premultiplied alpha via `UpdateLayeredWindow`.
//! - **Linux**: honest `Unavailable` capability reporting without panicking or faking; remote
//!   and floating-window cursor streams remain synchronized through [`crate::presence::CursorPresenceHub`].

use crate::error::{EngineResult, RemoteEngineError};
use crate::is_headless_test_env;
use gpui_telegram_proto::{
    AgentCursorPresenceDto, NativeCursorOverlayConfigDto, NativeCursorOverlayStyle,
};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Square pixel dimension of the software-rasterized cursor overlay bitmap.
pub const OVERLAY_BITMAP_SIZE: u32 = 96;
/// Pointer tip X hotspot inside the `96x96` overlay bitmap.
pub const OVERLAY_HOTSPOT_X: i32 = 28;
/// Pointer tip Y hotspot inside the `96x96` overlay bitmap.
pub const OVERLAY_HOTSPOT_Y: i32 = 28;
/// Default accent color (`#3B82F6`) encoded as `0xAARRGGBB`.
pub const DEFAULT_OVERLAY_COLOR_ARGB: u32 = 0xFF3B_82F6;

/// Self-describing host capability probe for the native click-through cursor overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorOverlayCapabilities {
    pub supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    pub click_through_guaranteed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limitation: Option<String>,
}

/// Command passed to platform native overlay backends on each cursor sync.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorOverlayRenderCommand {
    pub session_id: String,
    pub label: String,
    pub x: i32,
    pub y: i32,
    pub argb_color: u32,
    pub style: NativeCursorOverlayStyle,
    pub show_halo: bool,
    pub trigger_ripple: bool,
    pub active_action: Option<String>,
}

/// Observable render state tracked by [`NativeCursorOverlayManager`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CursorOverlayRenderState {
    pub visible: bool,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub x: i32,
    pub y: i32,
    pub argb_color: u32,
    pub style: NativeCursorOverlayStyle,
    pub halo: bool,
    pub click_ripple: bool,
    pub ripple_count: u64,
    pub update_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_action: Option<String>,
    pub updated_at_ms: i64,
    pub native_rendered: bool,
}

/// Pluggable platform backend trait for rendering the local click-through Agent cursor overlay.
pub trait CursorOverlayBackend: Send + Sync {
    fn capabilities(&self) -> CursorOverlayCapabilities;
    /// Renders or repositions the native overlay. Returns `Ok(true)` if rendered natively,
    /// `Ok(false)` if honestly unavailable on this host/environment.
    fn render(&self, cmd: &CursorOverlayRenderCommand) -> EngineResult<bool>;
    fn hide(&self);
    /// Returns `true` when `(x, y)` on `window_id` is visibly exposed on screen (not covered by
    /// another opaque normal-layer window such as Fabushi's main window, minimized, or off-Space).
    fn is_target_point_visible(&self, _window_id: u64, _x: i32, _y: i32) -> bool {
        true
    }
    /// Returns `true` when `(x, y)` sits directly over Fabushi's own normal-layer app window
    /// (prevents stray Desktop-scoped AI cursors from painting over Fabushi's titlebar or chat UI).
    fn is_point_covered_by_self_app(&self, _x: i32, _y: i32) -> bool {
        false
    }
}

/// Parses `#RRGGBB` or `#RRGGBBAA` into `0xAARRGGBB`, falling back safely to `#3B82F6`.
pub fn parse_session_color_argb(hex: &str) -> u32 {
    let trimmed = hex.trim();
    let Some(digits) = trimmed.strip_prefix('#') else {
        return DEFAULT_OVERLAY_COLOR_ARGB;
    };
    if digits.len() == 6 {
        if let Ok(rgb) = u32::from_str_radix(digits, 16) {
            return 0xFF00_0000 | rgb;
        }
    } else if digits.len() == 8 {
        if let Ok(rgba) = u32::from_str_radix(digits, 16) {
            let r = (rgba >> 24) & 0xFF;
            let g = (rgba >> 16) & 0xFF;
            let b = (rgba >> 8) & 0xFF;
            let a = rgba & 0xFF;
            return (a << 24) | (r << 16) | (g << 8) | b;
        }
    }
    DEFAULT_OVERLAY_COLOR_ARGB
}

/// Extracts `(r, g, b)` components from a `0xAARRGGBB` color value.
pub fn argb_to_rgb(argb: u32) -> (u8, u8, u8) {
    (
        ((argb >> 16) & 0xFF) as u8,
        ((argb >> 8) & 0xFF) as u8,
        (argb & 0xFF) as u8,
    )
}

/// Returns `true` when the CUA action represents a discrete click/press/drag interaction that
/// should emit a visual click-ripple animation.
pub fn action_triggers_click_ripple(action: Option<&str>) -> bool {
    let Some(raw) = action else {
        return false;
    };
    let low = raw.trim().to_ascii_lowercase();
    low.starts_with("click")
        || low.starts_with("left_click")
        || low.starts_with("right_click")
        || low.starts_with("middle_click")
        || low.starts_with("double_click")
        || low.starts_with("press")
        || low.starts_with("tap")
        || low.starts_with("down")
        || low.starts_with("mouse_down")
        || low.starts_with("drag")
}

/// Software-rasterizes a `96x96` premultiplied BGRA8 cursor + halo + click-ripple sprite.
///
/// Used directly by Windows `UpdateLayeredWindow` (`ULW_ALPHA`) and verified cross-platform.
pub fn rasterize_cursor_overlay_bgra(
    rgb: (u8, u8, u8),
    style: NativeCursorOverlayStyle,
    show_halo: bool,
    ripple_progress: f32,
) -> Vec<u8> {
    let size = OVERLAY_BITMAP_SIZE as usize;
    let mut buf = vec![0u8; size * size * 4];
    let (ar, ag, ab) = rgb;

    let tip_x = OVERLAY_HOTSPOT_X as f32;
    let tip_y = OVERLAY_HOTSPOT_Y as f32;

    let halo_radius: f32 = match style {
        NativeCursorOverlayStyle::Classic => 14.0,
        NativeCursorOverlayStyle::Magnetic => 22.0,
        NativeCursorOverlayStyle::Adaptive => 18.0,
    };
    let ripple_prog = ripple_progress.clamp(0.0, 1.0);
    let ripple_radius = 8.0 + ripple_prog * 22.0;
    let ripple_alpha = if ripple_prog > 0.0 && ripple_prog < 1.0 {
        (1.0 - ripple_prog) * 0.85
    } else {
        0.0
    };

    // Classic sharp arrow polygon anchored at `(tip_x, tip_y)` (top-down coordinates).
    let poly: [(f32, f32); 7] = [
        (tip_x, tip_y),
        (tip_x, tip_y + 21.0),
        (tip_x + 5.5, tip_y + 16.0),
        (tip_x + 10.5, tip_y + 25.0),
        (tip_x + 13.8, tip_y + 23.3),
        (tip_x + 8.8, tip_y + 14.5),
        (tip_x + 15.5, tip_y + 14.2),
    ];

    for py in 0..size {
        for px in 0..size {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            let dx = fx - tip_x;
            let dy = fy - tip_y;
            let dist = (dx * dx + dy * dy).sqrt();

            let mut out_r = 0.0f32;
            let mut out_g = 0.0f32;
            let mut out_b = 0.0f32;
            let mut out_a = 0.0f32;

            // 1. Translucent halo fill + ring.
            if show_halo && dist <= halo_radius + 1.5 {
                let fill_a: f32 = if dist <= halo_radius { 0.18 } else { 0.0 };
                let ring_a: f32 = if (dist - halo_radius).abs() <= 1.3 {
                    0.58
                } else {
                    0.0
                };
                let src_a = fill_a.max(ring_a);
                if src_a > 0.0 {
                    blend_over(
                        &mut out_r,
                        &mut out_g,
                        &mut out_b,
                        &mut out_a,
                        f32::from(ar),
                        f32::from(ag),
                        f32::from(ab),
                        src_a,
                    );
                }
            }

            // 2. Expanding click ripple ring.
            if ripple_alpha > 0.0 && (dist - ripple_radius).abs() <= 1.8 {
                blend_over(
                    &mut out_r,
                    &mut out_g,
                    &mut out_b,
                    &mut out_a,
                    f32::from(ar),
                    f32::from(ag),
                    f32::from(ab),
                    ripple_alpha,
                );
            }

            // 3. Arrow polygon with crisp white outline.
            let inside = point_in_polygon(fx, fy, &poly);
            let edge_dist = min_distance_to_polygon_edges(fx, fy, &poly);
            if inside {
                if edge_dist <= 1.35 {
                    blend_over(
                        &mut out_r,
                        &mut out_g,
                        &mut out_b,
                        &mut out_a,
                        255.0,
                        255.0,
                        255.0,
                        1.0,
                    );
                } else {
                    blend_over(
                        &mut out_r,
                        &mut out_g,
                        &mut out_b,
                        &mut out_a,
                        f32::from(ar),
                        f32::from(ag),
                        f32::from(ab),
                        1.0,
                    );
                }
            } else if edge_dist <= 1.15 {
                let aa = (1.15 - edge_dist).clamp(0.0, 1.0);
                blend_over(
                    &mut out_r,
                    &mut out_g,
                    &mut out_b,
                    &mut out_a,
                    255.0,
                    255.0,
                    255.0,
                    aa,
                );
            }

            let idx = (py * size + px) * 4;
            let a_clamped = out_a.clamp(0.0, 1.0);
            // Premultiplied BGRA8 layout required by Win32 UpdateLayeredWindow (AC_SRC_ALPHA).
            buf[idx] = (out_b * a_clamped).round().clamp(0.0, 255.0) as u8;
            buf[idx + 1] = (out_g * a_clamped).round().clamp(0.0, 255.0) as u8;
            buf[idx + 2] = (out_r * a_clamped).round().clamp(0.0, 255.0) as u8;
            buf[idx + 3] = (a_clamped * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    buf
}

#[allow(clippy::too_many_arguments)]
fn blend_over(
    dst_r: &mut f32,
    dst_g: &mut f32,
    dst_b: &mut f32,
    dst_a: &mut f32,
    src_r: f32,
    src_g: f32,
    src_b: f32,
    src_a: f32,
) {
    let inv = 1.0 - src_a;
    let out_a = src_a + *dst_a * inv;
    if out_a <= 1e-5 {
        *dst_r = 0.0;
        *dst_g = 0.0;
        *dst_b = 0.0;
        *dst_a = 0.0;
        return;
    }
    *dst_r = (src_r * src_a + *dst_r * *dst_a * inv) / out_a;
    *dst_g = (src_g * src_a + *dst_g * *dst_a * inv) / out_a;
    *dst_b = (src_b * src_a + *dst_b * *dst_a * inv) / out_a;
    *dst_a = out_a;
}

fn point_in_polygon(px: f32, py: f32, poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        let crosses = ((yi > py) != (yj > py))
            && (px < (xj - xi) * (py - yi) / ((yj - yi) + 1e-6) + xi);
        if crosses {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn min_distance_to_polygon_edges(px: f32, py: f32, poly: &[(f32, f32)]) -> f32 {
    let mut min_d = f32::MAX;
    for i in 0..poly.len() {
        let (x1, y1) = poly[i];
        let (x2, y2) = poly[(i + 1) % poly.len()];
        let vx = x2 - x1;
        let vy = y2 - y1;
        let len_sq = vx * vx + vy * vy;
        let t = if len_sq > 1e-6 {
            (((px - x1) * vx + (py - y1) * vy) / len_sq).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let cx = x1 + t * vx;
        let cy = y1 + t * vy;
        let d = ((px - cx) * (px - cx) + (py - cy) * (py - cy)).sqrt();
        if d < min_d {
            min_d = d;
        }
    }
    min_d
}

/// Honestly probes whether the native click-through Agent cursor overlay is available on this host.
pub fn probe_cursor_overlay_capabilities() -> CursorOverlayCapabilities {
    if is_headless_test_env() {
        return CursorOverlayCapabilities {
            supported: false,
            backend: Some("headless_cursor_overlay".to_string()),
            click_through_guaranteed: true,
            limitation: Some(
                "native OS cursor overlay window is disabled in headless test mode; state sync remains active"
                    .to_string(),
            ),
        };
    }

    #[cfg(target_os = "macos")]
    {
        macos_overlay::capabilities()
    }

    #[cfg(target_os = "windows")]
    {
        windows_overlay::capabilities()
    }

    #[cfg(target_os = "linux")]
    {
        linux_overlay::capabilities()
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        CursorOverlayCapabilities {
            supported: false,
            backend: None,
            click_through_guaranteed: false,
            limitation: Some(format!(
                "native click-through cursor overlay is unsupported on {}",
                std::env::consts::OS
            )),
        }
    }
}

#[derive(Debug, Default)]
struct HeadlessNoopOverlayBackend;

impl CursorOverlayBackend for HeadlessNoopOverlayBackend {
    fn capabilities(&self) -> CursorOverlayCapabilities {
        probe_cursor_overlay_capabilities()
    }

    fn render(&self, _cmd: &CursorOverlayRenderCommand) -> EngineResult<bool> {
        Ok(false)
    }

    fn hide(&self) {}
}

#[cfg(target_os = "macos")]
mod macos_overlay {
    use super::*;
    use std::ffi::{CString, c_char};

    unsafe extern "C" {
        fn fabushi_cursor_overlay_is_available() -> bool;
        fn fabushi_cursor_overlay_update(
            screen_x: f64,
            screen_y: f64,
            argb_color: u32,
            style_code: i32,
            show_halo: bool,
            trigger_ripple: bool,
            label_utf8: *const c_char,
        ) -> bool;
        fn fabushi_cursor_overlay_hide();
        fn fabushi_is_point_visible_for_window(
            window_id: u32,
            screen_x: f64,
            screen_y: f64,
        ) -> bool;
        fn fabushi_is_point_covered_by_self_window(screen_x: f64, screen_y: f64) -> bool;
    }

    pub fn capabilities() -> CursorOverlayCapabilities {
        let available = unsafe { fabushi_cursor_overlay_is_available() };
        CursorOverlayCapabilities {
            supported: available,
            backend: Some("macos_appkit_nswindow_click_through".to_string()),
            click_through_guaranteed: available,
            limitation: if available {
                None
            } else {
                Some(
                    "macOS AppKit NSApplication is not active in this process; native overlay runs inside the Fabushi desktop app"
                        .to_string(),
                )
            },
        }
    }

    #[derive(Debug, Default)]
    pub struct MacOsCursorOverlayBackend;

    impl CursorOverlayBackend for MacOsCursorOverlayBackend {
        fn capabilities(&self) -> CursorOverlayCapabilities {
            capabilities()
        }

        fn render(&self, cmd: &CursorOverlayRenderCommand) -> EngineResult<bool> {
            let style_code = match cmd.style {
                NativeCursorOverlayStyle::Classic => 0,
                NativeCursorOverlayStyle::Magnetic => 1,
                NativeCursorOverlayStyle::Adaptive => 2,
            };
            let clean_label = cmd.label.replace('\0', "");
            let c_label = CString::new(clean_label).unwrap_or_else(|_| CString::new("AI").unwrap());
            let ok = unsafe {
                fabushi_cursor_overlay_update(
                    f64::from(cmd.x),
                    f64::from(cmd.y),
                    cmd.argb_color,
                    style_code,
                    cmd.show_halo,
                    cmd.trigger_ripple,
                    c_label.as_ptr(),
                )
            };
            Ok(ok)
        }

        fn hide(&self) {
            unsafe {
                fabushi_cursor_overlay_hide();
            }
        }

        fn is_target_point_visible(&self, window_id: u64, x: i32, y: i32) -> bool {
            let Ok(wid) = u32::try_from(window_id) else {
                return false;
            };
            if wid == 0 {
                return false;
            }
            unsafe { fabushi_is_point_visible_for_window(wid, f64::from(x), f64::from(y)) }
        }

        fn is_point_covered_by_self_app(&self, x: i32, y: i32) -> bool {
            unsafe { fabushi_is_point_covered_by_self_window(f64::from(x), f64::from(y)) }
        }
    }
}

#[cfg(target_os = "windows")]
mod windows_overlay {
    use super::*;
    use parking_lot::Mutex;
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::mpsc::{self, RecvTimeoutError, Sender};
    use std::time::{Duration, Instant};

    const WS_POPUP: u32 = 0x8000_0000;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_LAYERED: u32 = 0x0008_0000;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const SW_HIDE: i32 = 0;
    const SW_SHOWNOACTIVATE: i32 = 4;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const ULW_ALPHA: u32 = 0x0000_0002;
    const AC_SRC_OVER: u8 = 0;
    const AC_SRC_ALPHA: u8 = 1;
    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;
    const PM_REMOVE: u32 = 0x0001;

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: *mut c_void,
        h_icon: *mut c_void,
        h_cursor: *mut c_void,
        hbr_background: *mut c_void,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: *mut c_void,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Size {
        cx: i32,
        cy: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct BlendFunction {
        blend_op: u8,
        blend_flags: u8,
        source_constant_alpha: u8,
        alpha_format: u8,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct BitmapInfo {
        header: BitmapInfoHeader,
        colors: [u32; 1],
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Msg {
        hwnd: *mut c_void,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt: Point,
        lprivate: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(lpwcx: *const WndClassExW) -> u16;
        fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            hwnd_parent: *mut c_void,
            h_menu: *mut c_void,
            h_instance: *mut c_void,
            lp_param: *mut c_void,
        ) -> *mut c_void;
        fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn DestroyWindow(hwnd: *mut c_void) -> i32;
        fn ShowWindow(hwnd: *mut c_void, cmd_show: i32) -> i32;
        fn SetWindowPos(
            hwnd: *mut c_void,
            hwnd_insert_after: *mut c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        fn UpdateLayeredWindow(
            hwnd: *mut c_void,
            hdc_dst: *mut c_void,
            ppt_dst: *const Point,
            psize: *const Size,
            hdc_src: *mut c_void,
            ppt_src: *const Point,
            cr_key: u32,
            pblend: *const BlendFunction,
            dw_flags: u32,
        ) -> i32;
        fn GetDC(hwnd: *mut c_void) -> *mut c_void;
        fn ReleaseDC(hwnd: *mut c_void, hdc: *mut c_void) -> i32;
        fn PeekMessageW(
            lp_msg: *mut Msg,
            hwnd: *mut c_void,
            w_msg_filter_min: u32,
            w_msg_filter_max: u32,
            w_remove_msg: u32,
        ) -> i32;
        fn TranslateMessage(lp_msg: *const Msg) -> i32;
        fn DispatchMessageW(lp_msg: *const Msg) -> isize;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
        fn DeleteDC(hdc: *mut c_void) -> i32;
        fn CreateDIBSection(
            hdc: *mut c_void,
            pbmi: *const BitmapInfo,
            usage: u32,
            ppv_bits: *mut *mut c_void,
            h_section: *mut c_void,
            offset: u32,
        ) -> *mut c_void;
        fn SelectObject(hdc: *mut c_void, hgdiobj: *mut c_void) -> *mut c_void;
        fn DeleteObject(ho: *mut c_void) -> i32;
    }

    unsafe extern "system" fn overlay_wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn utf16_z(s: &str) -> Vec<u16> {
        let mut out: Vec<u16> = s.encode_utf16().collect();
        out.push(0);
        out
    }

    enum WinOverlayMsg {
        Render(CursorOverlayRenderCommand),
        Hide,
        Shutdown,
    }

    pub fn capabilities() -> CursorOverlayCapabilities {
        CursorOverlayCapabilities {
            supported: true,
            backend: Some("windows_layered_transparent_topmost".to_string()),
            click_through_guaranteed: true,
            limitation: None,
        }
    }

    pub struct WindowsCursorOverlayBackend {
        tx: Mutex<Option<Sender<WinOverlayMsg>>>,
    }

    impl Default for WindowsCursorOverlayBackend {
        fn default() -> Self {
            Self::new()
        }
    }

    impl WindowsCursorOverlayBackend {
        pub fn new() -> Self {
            Self {
                tx: Mutex::new(None),
            }
        }

        fn ensure_worker(&self) -> Option<Sender<WinOverlayMsg>> {
            let mut guard = self.tx.lock();
            if let Some(ref existing) = *guard {
                return Some(existing.clone());
            }
            let (tx, rx) = mpsc::channel::<WinOverlayMsg>();
            let spawn_res = std::thread::Builder::new()
                .name("fabushi-win-cursor-overlay".to_string())
                .spawn(move || run_win_overlay_loop(rx));
            if spawn_res.is_ok() {
                *guard = Some(tx.clone());
                Some(tx)
            } else {
                None
            }
        }
    }

    impl CursorOverlayBackend for WindowsCursorOverlayBackend {
        fn capabilities(&self) -> CursorOverlayCapabilities {
            capabilities()
        }

        fn render(&self, cmd: &CursorOverlayRenderCommand) -> EngineResult<bool> {
            let Some(tx) = self.ensure_worker() else {
                return Ok(false);
            };
            Ok(tx.send(WinOverlayMsg::Render(cmd.clone())).is_ok())
        }

        fn hide(&self) {
            if let Some(ref tx) = *self.tx.lock() {
                let _ = tx.send(WinOverlayMsg::Hide);
            }
        }
    }

    impl Drop for WindowsCursorOverlayBackend {
        fn drop(&mut self) {
            if let Some(tx) = self.tx.lock().take() {
                let _ = tx.send(WinOverlayMsg::Shutdown);
            }
        }
    }

    fn run_win_overlay_loop(rx: mpsc::Receiver<WinOverlayMsg>) {
        let class_name = utf16_z("FabushiAgentCursorOverlayClass");
        let title = utf16_z("Fabushi Agent Cursor Overlay");
        let hinstance = unsafe { GetModuleHandleW(ptr::null()) };

        let wc = WndClassExW {
            cb_size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            lpfn_wnd_proc: overlay_wnd_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinstance,
            h_icon: ptr::null_mut(),
            h_cursor: ptr::null_mut(),
            hbr_background: ptr::null_mut(),
            lpsz_menu_name: ptr::null(),
            lpsz_class_name: class_name.as_ptr(),
            h_icon_sm: ptr::null_mut(),
        };
        unsafe {
            let _ = RegisterClassExW(&wc);
        }

        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_NOACTIVATE
            | WS_EX_TOOLWINDOW;
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                OVERLAY_BITMAP_SIZE as i32,
                OVERLAY_BITMAP_SIZE as i32,
                ptr::null_mut(),
                ptr::null_mut(),
                hinstance,
                ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            return;
        }

        let mut last_cmd: Option<CursorOverlayRenderCommand> = None;
        let mut ripple_start: Option<Instant> = None;

        loop {
            if !drain_win_messages(hwnd) {
                break;
            }
            let timeout = if ripple_start.is_some() {
                Duration::from_millis(16)
            } else {
                Duration::from_millis(250)
            };
            match rx.recv_timeout(timeout) {
                Ok(WinOverlayMsg::Render(cmd)) => {
                    if cmd.trigger_ripple {
                        ripple_start = Some(Instant::now());
                    }
                    let prog = ripple_progress_now(ripple_start);
                    blit_layered_cursor(hwnd, &cmd, prog);
                    last_cmd = Some(cmd);
                }
                Ok(WinOverlayMsg::Hide) => {
                    ripple_start = None;
                    last_cmd = None;
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                }
                Ok(WinOverlayMsg::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    if let (Some(cmd), Some(start)) = (last_cmd.as_ref(), ripple_start) {
                        let elapsed = start.elapsed().as_secs_f32();
                        let prog = (elapsed / 0.32).clamp(0.0, 1.0);
                        if prog >= 1.0 {
                            ripple_start = None;
                            blit_layered_cursor(hwnd, cmd, 0.0);
                        } else {
                            blit_layered_cursor(hwnd, cmd, prog);
                        }
                    }
                }
            }
        }

        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    fn ripple_progress_now(start: Option<Instant>) -> f32 {
        match start {
            Some(t0) => {
                let p = t0.elapsed().as_secs_f32() / 0.32;
                if p >= 1.0 { 0.0 } else { p.max(0.05) }
            }
            None => 0.0,
        }
    }

    fn drain_win_messages(hwnd: *mut c_void) -> bool {
        const WM_QUIT: u32 = 0x0012;
        let mut msg = Msg::default();
        while unsafe { PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) } != 0 {
            if msg.message == WM_QUIT {
                return false;
            }
            let _ = (
                msg.hwnd,
                msg.wparam,
                msg.lparam,
                msg.time,
                msg.pt.x,
                msg.pt.y,
                msg.lprivate,
            );
            unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
        true
    }

    fn blit_layered_cursor(
        hwnd: *mut c_void,
        cmd: &CursorOverlayRenderCommand,
        ripple_progress: f32,
    ) {
        let size = OVERLAY_BITMAP_SIZE as i32;
        let bgra = rasterize_cursor_overlay_bgra(
            argb_to_rgb(cmd.argb_color),
            cmd.style,
            cmd.show_halo,
            ripple_progress,
        );
        let screen_dc = unsafe { GetDC(ptr::null_mut()) };
        if screen_dc.is_null() {
            return;
        }
        let mem_dc = unsafe { CreateCompatibleDC(screen_dc) };
        if mem_dc.is_null() {
            unsafe {
                let _ = ReleaseDC(ptr::null_mut(), screen_dc);
            }
            return;
        }

        let bmi = BitmapInfo {
            header: BitmapInfoHeader {
                bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                bi_width: size,
                bi_height: -size, // top-down DIB
                bi_planes: 1,
                bi_bit_count: 32,
                bi_compression: BI_RGB,
                bi_size_image: bgra.len() as u32,
                ..Default::default()
            },
            colors: [0],
        };

        let mut bits_ptr: *mut c_void = ptr::null_mut();
        let dib = unsafe {
            CreateDIBSection(
                mem_dc,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits_ptr,
                ptr::null_mut(),
                0,
            )
        };
        if !dib.is_null() && !bits_ptr.is_null() {
            unsafe {
                ptr::copy_nonoverlapping(bgra.as_ptr(), bits_ptr as *mut u8, bgra.len());
                let old = SelectObject(mem_dc, dib);
                let pt_dst = Point {
                    x: cmd.x.saturating_sub(OVERLAY_HOTSPOT_X),
                    y: cmd.y.saturating_sub(OVERLAY_HOTSPOT_Y),
                };
                let pt_src = Point { x: 0, y: 0 };
                let win_size = Size { cx: size, cy: size };
                let blend = BlendFunction {
                    blend_op: AC_SRC_OVER,
                    blend_flags: 0,
                    source_constant_alpha: 255,
                    alpha_format: AC_SRC_ALPHA,
                };
                let _ = UpdateLayeredWindow(
                    hwnd,
                    screen_dc,
                    &pt_dst,
                    &win_size,
                    mem_dc,
                    &pt_src,
                    0,
                    &blend,
                    ULW_ALPHA,
                );
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let hwnd_topmost = (-1isize) as *mut c_void;
                let _ = SetWindowPos(
                    hwnd,
                    hwnd_topmost,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                let _ = SelectObject(mem_dc, old);
                let _ = DeleteObject(dib);
            }
        }
        unsafe {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(ptr::null_mut(), screen_dc);
        }
    }
}

#[cfg(target_os = "linux")]
mod linux_overlay {
    use super::*;
    use crate::ax_platform::DisplayServerKind;

    pub fn capabilities() -> CursorOverlayCapabilities {
        let ds = crate::capabilities::current_display_server();
        match ds {
            DisplayServerKind::Wayland => CursorOverlayCapabilities {
                supported: false,
                backend: Some("linux_wayland_unavailable".to_string()),
                click_through_guaranteed: false,
                limitation: Some(
                    "Wayland forbids global client-positioned click-through cursor overlays; floating-window and remote cursor streams remain active"
                        .to_string(),
                ),
            },
            DisplayServerKind::X11 => CursorOverlayCapabilities {
                supported: false,
                backend: Some("linux_x11_overlay_unavailable".to_string()),
                click_through_guaranteed: false,
                limitation: Some(
                    "native X11 transparent compositor cursor overlay is not active in this build; floating-window and remote cursor presence streams remain active"
                        .to_string(),
                ),
            },
            _ => CursorOverlayCapabilities {
                supported: false,
                backend: None,
                click_through_guaranteed: false,
                limitation: Some(
                    "no active Linux interactive display server detected for local cursor overlay"
                        .to_string(),
                ),
            },
        }
    }

    #[derive(Debug, Default)]
    pub struct LinuxCursorOverlayBackend;

    impl CursorOverlayBackend for LinuxCursorOverlayBackend {
        fn capabilities(&self) -> CursorOverlayCapabilities {
            capabilities()
        }

        fn render(&self, _cmd: &CursorOverlayRenderCommand) -> EngineResult<bool> {
            // Honest unavailable degradation on Linux without panicking or fabricating state.
            Ok(false)
        }

        fn hide(&self) {}
    }
}

fn default_overlay_backend() -> Arc<dyn CursorOverlayBackend> {
    if is_headless_test_env() {
        return Arc::new(HeadlessNoopOverlayBackend);
    }
    #[cfg(target_os = "macos")]
    {
        Arc::new(macos_overlay::MacOsCursorOverlayBackend)
    }
    #[cfg(target_os = "windows")]
    {
        Arc::new(windows_overlay::WindowsCursorOverlayBackend::new())
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(linux_overlay::LinuxCursorOverlayBackend)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Arc::new(HeadlessNoopOverlayBackend)
    }
}

/// Manages local click-through transparent Agent cursor overlay rendering and synchronizes
/// automatically with [`crate::presence::CursorPresenceHub`], planning 120Hz smooth living
/// pointer trajectories via [`crate::cursor_motion`].
pub struct NativeCursorOverlayManager {
    config: RwLock<NativeCursorOverlayConfigDto>,
    state: RwLock<CursorOverlayRenderState>,
    last_trajectory: RwLock<Option<crate::cursor_motion::PlannedTrajectory>>,
    chips: RwLock<CursorHudChipsSnapshot>,
    active_target_window_id: RwLock<Option<u64>>,
    last_rendered_cmd: RwLock<Option<CursorOverlayRenderCommand>>,
    backend: Arc<dyn CursorOverlayBackend>,
}

/// Live HUD chips & target-window border glow metadata tracked alongside the native cursor overlay.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CursorHudChipsSnapshot {
    pub cursor_shape: gpui_telegram_proto::CursorShape,
    pub motion_style: gpui_telegram_proto::CursorMotionStyle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_combo_chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_window_bounds: Option<[i32; 4]>,
}

impl std::fmt::Debug for NativeCursorOverlayManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeCursorOverlayManager")
            .field("config", &*self.config.read())
            .field("state", &*self.state.read())
            .field("active_target_window_id", &*self.active_target_window_id.read())
            .finish()
    }
}

impl Default for NativeCursorOverlayManager {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeCursorOverlayManager {
    pub fn new() -> Self {
        Self::with_config(NativeCursorOverlayConfigDto::default())
    }

    pub fn with_config(config: NativeCursorOverlayConfigDto) -> Self {
        Self::with_backend(config, default_overlay_backend())
    }

    pub fn with_backend(
        config: NativeCursorOverlayConfigDto,
        backend: Arc<dyn CursorOverlayBackend>,
    ) -> Self {
        let argb = parse_session_color_argb(&config.session_color_hex);
        let initial_state = CursorOverlayRenderState {
            enabled: config.enabled,
            argb_color: argb,
            style: config.style,
            halo: config.halo,
            click_ripple: config.click_ripple,
            ..CursorOverlayRenderState::default()
        };
        let initial_chips = CursorHudChipsSnapshot {
            cursor_shape: gpui_telegram_proto::CursorShape::Arrow,
            motion_style: config.style.to_motion_style(),
            ..CursorHudChipsSnapshot::default()
        };
        Self {
            config: RwLock::new(config),
            state: RwLock::new(initial_state),
            last_trajectory: RwLock::new(None),
            chips: RwLock::new(initial_chips),
            active_target_window_id: RwLock::new(None),
            last_rendered_cmd: RwLock::new(None),
            backend,
        }
    }

    pub fn capabilities(&self) -> CursorOverlayCapabilities {
        self.backend.capabilities()
    }

    pub fn config(&self) -> NativeCursorOverlayConfigDto {
        self.config.read().clone()
    }

    /// Sets (or clears) the OS window ID currently controlled by the Agent so the occlusion gate
    /// suppresses the native overlay whenever the target window is covered or off-Space.
    pub fn set_active_target_window(&self, window_id: Option<u64>) {
        *self.active_target_window_id.write() = window_id.filter(|&id| id != 0);
    }

    /// Returns the currently tracked target OS window ID for occlusion gating, if any.
    pub fn active_target_window(&self) -> Option<u64> {
        *self.active_target_window_id.read()
    }

    /// Returns the most recently planned 120Hz cursor trajectory for smooth UI playback.
    pub fn last_planned_trajectory(&self) -> Option<crate::cursor_motion::PlannedTrajectory> {
        self.last_trajectory.read().clone()
    }

    /// Returns current HUD chip badges (key-combo, delivery, target) and target window glow bounds.
    pub fn chips_snapshot(&self) -> CursorHudChipsSnapshot {
        self.chips.read().clone()
    }

    /// Updates overlay styling/enabled settings; immediately hides native overlay when disabled.
    pub fn set_config(
        &self,
        config: NativeCursorOverlayConfigDto,
    ) -> EngineResult<NativeCursorOverlayConfigDto> {
        if !config.is_valid_color_hex() {
            return Err(RemoteEngineError::InvalidArgument(format!(
                "invalid session_color_hex '{}'; expected #RRGGBB or #RRGGBBAA",
                config.session_color_hex
            )));
        }
        let argb = parse_session_color_argb(&config.session_color_hex);
        let enabled = config.enabled;
        *self.config.write() = config.clone();
        {
            let mut st = self.state.write();
            st.enabled = enabled;
            st.argb_color = argb;
            st.style = config.style;
            st.halo = config.halo;
            st.click_ripple = config.click_ripple;
            if !enabled {
                st.visible = false;
                st.native_rendered = false;
            }
        }
        if !enabled {
            *self.last_rendered_cmd.write() = None;
        }
        self.chips.write().motion_style = config.style.to_motion_style();
        if !enabled {
            self.backend.hide();
        }
        Ok(config)
    }

    pub fn set_enabled(&self, enabled: bool) {
        let mut cfg = self.config();
        cfg.enabled = enabled;
        let _ = self.set_config(cfg);
    }

    /// Synchronizes local native cursor overlay from a [`CursorPresenceHub`] update,
    /// planning a 120Hz living pointer trajectory from the prior cursor position and carrying
    /// key-combo/delivery/target HUD chips and target window border glow bounds.
    ///
    /// Human cursors (`is_human == true`) are ignored so the virtual Agent overlay never shadows
    /// the local user's hardware pointer. When an active target window is registered and its
    /// target point is occluded (e.g. behind Fabushi's main window or on another Space), the
    /// overlay is automatically hidden.
    pub fn sync_from_presence(&self, cursor: &AgentCursorPresenceDto) -> EngineResult<bool> {
        if cursor.is_human {
            return Ok(false);
        }
        let cfg = self.config();
        if !cfg.enabled {
            return Ok(false);
        }

        // Occlusion gate: never draw a floating Agent cursor "through" Fabushi's main window
        // or another covering app when the controlled target window is occluded or off-Space,
        // and for Desktop-scoped updates never paint over Fabushi's own titlebar/chat window.
        if let Some(target_wid) = self.active_target_window() {
            if !self.backend.is_target_point_visible(target_wid, cursor.x, cursor.y) {
                self.hide();
                return Ok(false);
            }
        } else if self.backend.is_point_covered_by_self_app(cursor.x, cursor.y) {
            self.hide();
            return Ok(false);
        }

        let argb = parse_session_color_argb(&cfg.session_color_hex);
        let trigger_ripple =
            cfg.click_ripple && action_triggers_click_ripple(cursor.active_action.as_deref());
        let motion_style = cursor
            .motion_style
            .unwrap_or_else(|| cfg.style.to_motion_style());
        let cursor_shape = cursor
            .cursor_shape
            .or_else(|| gpui_telegram_proto::CursorShape::parse_opt(&cursor.shape))
            .unwrap_or(gpui_telegram_proto::CursorShape::Arrow);

        // Compose rich HUD label carrying optional key-combo chip (e.g. `Agent · ⌘C`).
        let mut display_label = cursor.label.clone();
        if let Some(ref combo) = cursor.key_combo_chip {
            if !combo.trim().is_empty() {
                display_label = format!("{display_label} · {}", combo.trim());
            }
        }

        let cmd = CursorOverlayRenderCommand {
            session_id: cursor.session_id.clone(),
            label: display_label,
            x: cursor.x,
            y: cursor.y,
            argb_color: argb,
            style: cfg.style,
            show_halo: cfg.halo,
            trigger_ripple,
            active_action: cursor.active_action.clone(),
        };

        let (was_visible, prev_native_rendered, prev_pos) = {
            let st = self.state.read();
            let pos = if st.visible {
                crate::cursor_motion::Pt::new(f64::from(st.x), f64::from(st.y))
            } else {
                crate::cursor_motion::Pt::new(f64::from(cursor.x), f64::from(cursor.y))
            };
            (st.visible, st.native_rendered, pos)
        };

        // Deduplicate no-op visual updates when already visible with identical position/style/label
        // and no click ripple, avoiding redundant native AppKit/Win32 redraws.
        let is_redundant = !trigger_ripple
            && was_visible
            && self.last_rendered_cmd.read().as_ref().is_some_and(|prev| {
                prev.x == cmd.x
                    && prev.y == cmd.y
                    && prev.argb_color == cmd.argb_color
                    && prev.style == cmd.style
                    && prev.show_halo == cmd.show_halo
                    && prev.label == cmd.label
            });

        if is_redundant {
            *self.chips.write() = CursorHudChipsSnapshot {
                cursor_shape,
                motion_style,
                key_combo_chip: cursor.key_combo_chip.clone(),
                delivery_chip: cursor.delivery_chip.clone(),
                target_chip: cursor.target_chip.clone(),
                target_window_bounds: cursor.target_window_bounds,
            };
            let mut st = self.state.write();
            st.active_session_id = Some(cursor.session_id.clone());
            st.last_action = cursor.active_action.clone();
            st.updated_at_ms = if cursor.updated_at_ms > 0 {
                cursor.updated_at_ms
            } else {
                chrono::Utc::now().timestamp_millis()
            };
            return Ok(prev_native_rendered);
        }

        // Plan a 120Hz smooth trajectory from the previous position when the pointer moved.
        let next_pos = crate::cursor_motion::Pt::new(f64::from(cursor.x), f64::from(cursor.y));
        let motion_params = crate::cursor_motion::MotionParams {
            style: motion_style,
            timing: crate::cursor_motion::MotionTiming::Fitts,
            effects: crate::cursor_motion::MotionEffectFlags {
                halo_enabled: cfg.halo,
                click_ripple: cfg.click_ripple,
                ..Default::default()
            },
            ..Default::default()
        };
        let planned = crate::cursor_motion::plan_move(
            &motion_params,
            &crate::cursor_motion::MoveRequest {
                from: prev_pos,
                to: next_pos,
                target_rect: cursor.target_window_bounds.map(|b| {
                    [
                        f64::from(b[0]),
                        f64::from(b[1]),
                        f64::from(b[2].max(16)),
                        f64::from(b[3].max(16)),
                    ]
                }),
                seed: format!("{}|{}", cursor.session_id, cursor.updated_at_ms),
                ends_with_click: trigger_ripple,
            },
        );
        *self.last_trajectory.write() = Some(planned);

        let native_rendered = match self.backend.render(&cmd) {
            Ok(rendered) => rendered,
            Err(RemoteEngineError::Unavailable(_)) => false,
            Err(err) => return Err(err),
        };
        *self.last_rendered_cmd.write() = Some(cmd);

        *self.chips.write() = CursorHudChipsSnapshot {
            cursor_shape,
            motion_style,
            key_combo_chip: cursor.key_combo_chip.clone(),
            delivery_chip: cursor.delivery_chip.clone(),
            target_chip: cursor.target_chip.clone(),
            target_window_bounds: cursor.target_window_bounds,
        };

        let mut st = self.state.write();
        st.visible = true;
        st.enabled = true;
        st.active_session_id = Some(cursor.session_id.clone());
        st.label = Some(cursor.label.clone());
        st.x = cursor.x;
        st.y = cursor.y;
        st.argb_color = argb;
        st.style = cfg.style;
        st.halo = cfg.halo;
        st.click_ripple = cfg.click_ripple;
        st.last_action = cursor.active_action.clone();
        st.updated_at_ms = if cursor.updated_at_ms > 0 {
            cursor.updated_at_ms
        } else {
            chrono::Utc::now().timestamp_millis()
        };
        st.update_count = st.update_count.saturating_add(1);
        if trigger_ripple {
            st.ripple_count = st.ripple_count.saturating_add(1);
        }
        st.native_rendered = native_rendered;
        Ok(native_rendered)
    }

    /// Hides the native overlay window and resets visibility state.
    pub fn hide(&self) {
        self.backend.hide();
        *self.last_rendered_cmd.write() = None;
        {
            let mut st = self.state.write();
            st.visible = false;
            st.native_rendered = false;
        }
        *self.last_trajectory.write() = None;
        {
            let mut chips = self.chips.write();
            chips.key_combo_chip = None;
            chips.target_window_bounds = None;
        }
    }

    pub fn state_snapshot(&self) -> CursorOverlayRenderState {
        self.state.read().clone()
    }
}

impl Drop for NativeCursorOverlayManager {
    fn drop(&mut self) {
        self.backend.hide();
    }
}
