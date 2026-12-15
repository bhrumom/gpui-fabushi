#![cfg(target_os = "linux")]

//! Linux native single-window capture (CUA 2.0 parity).
//!
//! - On X11 / XWayland windows: verifies window existence and `MapState::VIEWABLE`, then
//!   runs a persistent MIT-SHM (`shm_create_segment` + `memmap2` + `shm_get_image`) fast path
//!   with 30s init-failure backoff per `DISPLAY`, clean `XGetImage` (`Z_PIXMAP`) fallback,
//!   and a 5s-bounded `import -window <xid> png:-` last resort (only after confirming window
//!   existence so ImageMagick never grabs the X server interactively).
//! - On pure Wayland (or native Wayland windows not exposed on X11): returns an honest
//!   `Unavailable` error explaining the compositor capture requirement instead of silently
//!   cropping the full desktop.

use crate::ax_platform::find_binary_on_path;
use crate::capture::{CaptureFormat, CapturedFrame, downscale_rgba_if_needed, encode_rgba_image};
use crate::error::{EngineResult, RemoteEngineError};
use image::RgbaImage;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use x11rb::connection::Connection as _;
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xproto::{
    ConnectionExt as _, Format, ImageFormat, ImageOrder, MapState, Setup, VisualClass, Visualtype,
};
use x11rb::rust_connection::RustConnection;

const MAX_CAPTURE_DIM: u32 = 16_384;
const MAX_CAPTURE_BYTES: usize = 256 * 1024 * 1024;
const XSHM_INIT_RETRY_BACKOFF: Duration = Duration::from_secs(30);
const IMPORT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_IMPORT_BYTES: u64 = 64 * 1024 * 1024;

/// Captures a single Linux window into an encoded [`CapturedFrame`].
pub fn capture_window_by_id(
    window_id: u64,
    max_width: Option<u32>,
    format: CaptureFormat,
    seq: u64,
) -> EngineResult<CapturedFrame> {
    let img = capture_window_rgba_by_id(window_id)?;
    let scaled = downscale_rgba_if_needed(img, max_width, None);
    encode_rgba_image(scaled, format, 0, seq)
}

/// Captures a single Linux window as an unobstructed [`RgbaImage`].
pub fn capture_window_rgba_by_id(window_id: u64) -> EngineResult<RgbaImage> {
    if window_id == 0 {
        return Err(RemoteEngineError::NotFound(
            "[window_not_found] window_id 0 is not valid".to_string(),
        ));
    }

    let display = current_display();
    let has_wayland = non_empty_env("WAYLAND_DISPLAY").is_some()
        || non_empty_env("HYPRLAND_INSTANCE_SIGNATURE").is_some();

    if display.is_empty() {
        if has_wayland
            || non_empty_env("XDG_SESSION_TYPE")
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("wayland"))
        {
            return Err(RemoteEngineError::Unavailable(
                "[background_unavailable] Linux Wayland single-window capture requires compositor \
                 screencopy/xdg-desktop-portal consent; refusing to silently crop the full desktop"
                    .to_string(),
            ));
        }
        return Err(RemoteEngineError::Unavailable(
            "no active X11 DISPLAY or Wayland compositor detected for window capture".to_string(),
        ));
    }

    let xid = match u32::try_from(window_id) {
        Ok(id) => id,
        Err(_) if has_wayland => {
            return Err(RemoteEngineError::Unavailable(format!(
                "[background_unavailable] window 0x{window_id:x} is a native Wayland window; \
                 single-window capture requires compositor screencopy/xdg-desktop-portal consent"
            )));
        }
        Err(_) => {
            return Err(RemoteEngineError::NotFound(format!(
                "[window_not_found] X11 window id 0x{window_id:x} exceeds 32-bit XID range"
            )));
        }
    };

    // Confirm existence and MapState::VIEWABLE before any capture or fallback.
    verify_x11_window_viewable(&display, xid, has_wayland)?;

    // 1. Persistent MIT-SHM fast path.
    let shm_err = match capture_via_xshm(&display, xid) {
        Ok(img) => return Ok(img),
        Err(err) => err.to_string(),
    };

    // 2. Clean in-process XGetImage fallback.
    let xget_err = match capture_via_xgetimage(&display, xid) {
        Ok(img) => return Ok(img),
        Err(err) => err.to_string(),
    };

    // 3. Bounded ImageMagick `import -window <xid> png:-` last resort.
    match capture_via_import(xid) {
        Ok(img) => Ok(img),
        Err(import_err) => Err(RemoteEngineError::Unavailable(format!(
            "Linux X11 window capture failed for 0x{xid:x} (MIT-SHM: {shm_err}; XGetImage: {xget_err}; import: {import_err})"
        ))),
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn current_display() -> String {
    non_empty_env("DISPLAY").unwrap_or_default()
}

fn verify_x11_window_viewable(display: &str, xid: u32, has_wayland: bool) -> EngineResult<()> {
    let (conn, _) = RustConnection::connect(Some(display)).map_err(|err| {
        RemoteEngineError::Unavailable(format!("failed to connect to X11 DISPLAY={display}: {err}"))
    })?;
    let attrs = conn
        .get_window_attributes(xid)
        .map_err(|err| RemoteEngineError::Unavailable(format!("X11 get_window_attributes failed: {err}")))?
        .reply()
        .map_err(|err| {
            if has_wayland {
                RemoteEngineError::Unavailable(format!(
                    "[background_unavailable] window 0x{xid:x} is not an X11 window (native Wayland \
                     windows require compositor screencopy/portal capture): {err}"
                ))
            } else {
                RemoteEngineError::NotFound(format!(
                    "[window_not_found] X11 window 0x{xid:x} does not exist: {err}"
                ))
            }
        })?;
    if attrs.map_state != MapState::VIEWABLE {
        return Err(RemoteEngineError::Unavailable(format!(
            "[minimized_or_hidden_window] X11 window 0x{xid:x} is not viewable (map_state={:?})",
            attrs.map_state
        )));
    }
    Ok(())
}

// ── Pixel decoding (TrueColor / DirectColor, 16/24/32 bpp, LSB/MSB) ─────────

#[derive(Clone)]
struct PixelCatalog {
    image_byte_order: ImageOrder,
    formats: Vec<Format>,
    visuals: Vec<Visualtype>,
}

#[derive(Clone, Copy)]
struct PackedLayout {
    byte_order: ImageOrder,
    bytes_per_pixel: usize,
    stride: usize,
    len: usize,
}

#[derive(Clone)]
struct PixelDecoder {
    layout: PackedLayout,
    red_mask: u32,
    green_mask: u32,
    blue_mask: u32,
    direct_colors: Option<Vec<[u8; 3]>>,
}

impl PixelCatalog {
    fn from_setup(setup: &Setup) -> Self {
        Self {
            image_byte_order: setup.image_byte_order,
            formats: setup.pixmap_formats.clone(),
            visuals: setup
                .roots
                .iter()
                .flat_map(|screen| screen.allowed_depths.iter())
                .flat_map(|depth| depth.visuals.iter().copied())
                .collect(),
        }
    }

    fn packed_layout(&self, w: u32, h: u32, depth: u8) -> EngineResult<PackedLayout> {
        if w == 0 || h == 0 {
            return Err(RemoteEngineError::Unavailable(
                "[minimized_or_hidden_window] X11 window geometry is 0x0".to_string(),
            ));
        }
        if w > MAX_CAPTURE_DIM || h > MAX_CAPTURE_DIM {
            return Err(RemoteEngineError::Unavailable(format!(
                "X11 window geometry {w}x{h} exceeds max {MAX_CAPTURE_DIM}px"
            )));
        }
        let format = self
            .formats
            .iter()
            .find(|f| f.depth == depth)
            .ok_or_else(|| {
                RemoteEngineError::Unavailable(format!("no X11 pixmap format for depth {depth}"))
            })?;
        if !matches!(format.bits_per_pixel, 16 | 24 | 32) {
            return Err(RemoteEngineError::Unavailable(format!(
                "unsupported X11 bits_per_pixel {} for depth {depth}",
                format.bits_per_pixel
            )));
        }
        if !matches!(format.scanline_pad, 8 | 16 | 32) {
            return Err(RemoteEngineError::Unavailable(format!(
                "unsupported X11 scanline_pad {} for depth {depth}",
                format.scanline_pad
            )));
        }
        let row_bits = u64::from(w)
            .checked_mul(u64::from(format.bits_per_pixel))
            .ok_or_else(|| RemoteEngineError::Other("X11 row width overflow".to_string()))?;
        let pad = u64::from(format.scanline_pad);
        let stride_bits = row_bits
            .checked_add(pad - 1)
            .map(|bits| (bits / pad) * pad)
            .ok_or_else(|| RemoteEngineError::Other("X11 stride overflow".to_string()))?;
        let stride = usize::try_from(stride_bits / 8)
            .map_err(|_| RemoteEngineError::Other("X11 stride does not fit usize".to_string()))?;
        let len = stride
            .checked_mul(h as usize)
            .ok_or_else(|| RemoteEngineError::Other("X11 frame byte size overflow".to_string()))?;
        if len == 0 || len > MAX_CAPTURE_BYTES {
            return Err(RemoteEngineError::Unavailable(format!(
                "X11 window capture size {len} out of bounds"
            )));
        }
        Ok(PackedLayout {
            byte_order: self.image_byte_order,
            bytes_per_pixel: usize::from(format.bits_per_pixel / 8),
            stride,
            len,
        })
    }

    fn decoder(
        &self,
        conn: &RustConnection,
        window: u32,
        w: u32,
        h: u32,
        depth: u8,
        visual_id: u32,
    ) -> EngineResult<PixelDecoder> {
        let layout = self.packed_layout(w, h, depth)?;
        let visual = self
            .visuals
            .iter()
            .find(|v| v.visual_id == visual_id)
            .ok_or_else(|| {
                RemoteEngineError::Unavailable(format!(
                    "unknown X11 visual 0x{visual_id:x} for depth {depth}"
                ))
            })?;
        if !matches!(
            visual.class,
            VisualClass::TRUE_COLOR | VisualClass::DIRECT_COLOR
        ) {
            return Err(RemoteEngineError::Unavailable(format!(
                "unsupported X11 visual class {:?}",
                visual.class
            )));
        }
        for (label, mask) in [
            ("red", visual.red_mask),
            ("green", visual.green_mask),
            ("blue", visual.blue_mask),
        ] {
            if mask == 0 {
                return Err(RemoteEngineError::Unavailable(format!(
                    "X11 {label} mask is zero"
                )));
            }
            let normalized = mask >> mask.trailing_zeros();
            if (normalized & normalized.wrapping_add(1)) != 0 {
                return Err(RemoteEngineError::Unavailable(format!(
                    "X11 {label} mask 0x{mask:x} is not contiguous"
                )));
            }
        }
        if (visual.red_mask & visual.green_mask) != 0
            || (visual.red_mask & visual.blue_mask) != 0
            || (visual.green_mask & visual.blue_mask) != 0
        {
            return Err(RemoteEngineError::Unavailable(format!(
                "overlapping RGB masks for X11 visual 0x{visual_id:x}"
            )));
        }
        let direct_colors = if visual.class == VisualClass::DIRECT_COLOR {
            Some(query_direct_colors(conn, window, visual)?)
        } else {
            None
        };
        Ok(PixelDecoder {
            layout,
            red_mask: visual.red_mask,
            green_mask: visual.green_mask,
            blue_mask: visual.blue_mask,
            direct_colors,
        })
    }
}

fn query_direct_colors(
    conn: &RustConnection,
    window: u32,
    visual: &Visualtype,
) -> EngineResult<Vec<[u8; 3]>> {
    let masks = [visual.red_mask, visual.green_mask, visual.blue_mask];
    let entries = masks
        .iter()
        .map(|mask| (mask >> mask.trailing_zeros()) + 1)
        .max()
        .unwrap_or(0);
    if entries == 0 || entries > u32::from(visual.colormap_entries) {
        return Err(RemoteEngineError::Unavailable(
            "DirectColor masks exceed visual colormap entries".to_string(),
        ));
    }
    let attrs = conn
        .get_window_attributes(window)
        .map_err(|e| RemoteEngineError::Unavailable(format!("get_window_attributes failed: {e}")))?
        .reply()
        .map_err(|e| RemoteEngineError::Unavailable(format!("get_window_attributes reply: {e}")))?;
    let mut colors = Vec::with_capacity(entries as usize);
    for start in (0..entries).step_by(1024) {
        let pixels: Vec<u32> = (start..entries.min(start + 1024))
            .map(|idx| {
                masks.iter().fold(0u32, |px, mask| {
                    px | ((idx << mask.trailing_zeros()) & mask)
                })
            })
            .collect();
        let reply = conn
            .query_colors(attrs.colormap, &pixels)
            .map_err(|e| RemoteEngineError::Unavailable(format!("query_colors failed: {e}")))?
            .reply()
            .map_err(|e| RemoteEngineError::Unavailable(format!("query_colors reply: {e}")))?;
        if reply.colors.len() != pixels.len() {
            return Err(RemoteEngineError::Unavailable(
                "incomplete DirectColor query_colors response".to_string(),
            ));
        }
        colors.extend(reply.colors.iter().map(|c| {
            [c.red, c.green, c.blue].map(|v| ((u32::from(v) + 128) / 257) as u8)
        }));
    }
    Ok(colors)
}

fn component_to_u8(pixel: u32, mask: u32) -> u8 {
    let shifted_mask = mask >> mask.trailing_zeros();
    let val = (pixel & mask) >> mask.trailing_zeros();
    ((u64::from(val) * 255 + u64::from(shifted_mask) / 2) / u64::from(shifted_mask)) as u8
}

fn decode_zpixmap_to_rgba(
    data: &[u8],
    w: u32,
    h: u32,
    decoder: &PixelDecoder,
) -> EngineResult<RgbaImage> {
    if data.len() != decoder.layout.len {
        return Err(RemoteEngineError::Other(format!(
            "X11 pixel buffer length {} != expected {} ({w}x{h})",
            data.len(),
            decoder.layout.len
        )));
    }
    let rgba_len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| RemoteEngineError::Other("RGBA buffer size overflow".to_string()))?;
    let mut rgba = Vec::with_capacity(rgba_len);
    let masks = [decoder.red_mask, decoder.green_mask, decoder.blue_mask];

    for y in 0..h as usize {
        let row = &data[y * decoder.layout.stride..(y + 1) * decoder.layout.stride];
        for x in 0..w as usize {
            let start = x * decoder.layout.bytes_per_pixel;
            let bytes = &row[start..start + decoder.layout.bytes_per_pixel];
            let pixel = if decoder.layout.byte_order == ImageOrder::LSB_FIRST {
                bytes.iter().enumerate().fold(0u32, |acc, (idx, b)| {
                    acc | (u32::from(*b) << (idx * 8))
                })
            } else if decoder.layout.byte_order == ImageOrder::MSB_FIRST {
                bytes
                    .iter()
                    .fold(0u32, |acc, b| (acc << 8) | u32::from(*b))
            } else {
                return Err(RemoteEngineError::Unavailable(
                    "unsupported X11 image byte order".to_string(),
                ));
            };
            for (ch, mask) in masks.into_iter().enumerate() {
                let value = match &decoder.direct_colors {
                    Some(colors) => {
                        let idx = ((pixel & mask) >> mask.trailing_zeros()) as usize;
                        colors.get(idx).map_or(0, |c| c[ch])
                    }
                    None => component_to_u8(pixel, mask),
                };
                rgba.push(value);
            }
            rgba.push(255);
        }
    }

    RgbaImage::from_raw(w, h, rgba)
        .ok_or_else(|| RemoteEngineError::Other("failed to construct X11 RgbaImage".to_string()))
}

// ── Persistent MIT-SHM session ───────────────────────────────────────────────

struct ShmBuffer {
    seg: u32,
    map: memmap2::MmapMut,
    capacity: usize,
}

struct XShmSession {
    display: String,
    conn: RustConnection,
    pixels: PixelCatalog,
    buffer: Option<ShmBuffer>,
}

enum XShmState {
    Uninit,
    Unsupported {
        display: String,
        reason: String,
        retry_after: Instant,
    },
    Ready(Box<XShmSession>),
}

impl Drop for XShmSession {
    fn drop(&mut self) {
        let _ = self.detach_buffer();
    }
}

struct RawX11Frame {
    data: Vec<u8>,
    w: u32,
    h: u32,
    decoder: PixelDecoder,
}

impl XShmSession {
    fn connect(display: String) -> EngineResult<Self> {
        let (conn, _) = RustConnection::connect(Some(&display)).map_err(|e| {
            RemoteEngineError::Unavailable(format!("X11 connect for MIT-SHM failed: {e}"))
        })?;
        let pixels = PixelCatalog::from_setup(conn.setup());
        let ver = conn
            .shm_query_version()
            .map_err(|e| RemoteEngineError::Unavailable(format!("shm_query_version request: {e}")))?
            .reply()
            .map_err(|e| RemoteEngineError::Unavailable(format!("shm_query_version reply: {e}")))?;
        if ver.major_version < 1 || (ver.major_version == 1 && ver.minor_version < 2) {
            return Err(RemoteEngineError::Unavailable(format!(
                "MIT-SHM {}.{} < 1.2 (CreateSegment unsupported)",
                ver.major_version, ver.minor_version
            )));
        }
        Ok(Self {
            display,
            conn,
            pixels,
            buffer: None,
        })
    }

    fn detach_buffer(&mut self) -> EngineResult<()> {
        if let Some(buf) = self.buffer.take() {
            let seg = buf.seg;
            let detach = self
                .conn
                .shm_detach(seg)
                .map_err(|e| RemoteEngineError::Other(format!("shm_detach request: {e}")))
                .and_then(|c| {
                    c.check()
                        .map_err(|e| RemoteEngineError::Other(format!("shm_detach reply: {e}")))
                });
            drop(buf);
            detach?;
        }
        Ok(())
    }

    fn ensure_buffer(&mut self, need: usize) -> EngineResult<()> {
        if need == 0 || need > MAX_CAPTURE_BYTES {
            return Err(RemoteEngineError::Unavailable(format!(
                "SHM buffer size {need} out of bounds"
            )));
        }
        if self.buffer.as_ref().is_some_and(|b| b.capacity >= need) {
            return Ok(());
        }
        self.detach_buffer()?;
        let size_u32 = u32::try_from(need)
            .map_err(|_| RemoteEngineError::Other("SHM buffer exceeds u32".to_string()))?;
        let seg = self
            .conn
            .generate_id()
            .map_err(|e| RemoteEngineError::Unavailable(format!("generate_id failed: {e}")))?;
        let reply = self
            .conn
            .shm_create_segment(seg, size_u32, false)
            .map_err(|e| {
                RemoteEngineError::Unavailable(format!("shm_create_segment request: {e}"))
            })?
            .reply()
            .map_err(|e| {
                RemoteEngineError::Unavailable(format!("shm_create_segment reply: {e}"))
            })?;
        let fd = reply.shm_fd;
        let map = match unsafe { memmap2::MmapOptions::new().len(need).map_mut(&fd) } {
            Ok(m) => m,
            Err(err) => {
                if let Ok(c) = self.conn.shm_detach(seg) {
                    let _ = c.check();
                }
                return Err(RemoteEngineError::Unavailable(format!(
                    "mmap MIT-SHM segment failed: {err}"
                )));
            }
        };
        drop(fd);
        self.buffer = Some(ShmBuffer {
            seg,
            map,
            capacity: need,
        });
        Ok(())
    }

    fn capture_raw(&mut self, xid: u32) -> EngineResult<RawX11Frame> {
        let geom = self
            .conn
            .get_geometry(xid)
            .map_err(|e| RemoteEngineError::Unavailable(format!("get_geometry request: {e}")))?
            .reply()
            .map_err(|e| RemoteEngineError::Unavailable(format!("get_geometry reply: {e}")))?;
        let w = u32::from(geom.width);
        let h = u32::from(geom.height);
        let layout = self.pixels.packed_layout(w, h, geom.depth)?;
        let need = layout.len;

        self.ensure_buffer(need)?;
        let seg = self
            .buffer
            .as_ref()
            .ok_or_else(|| RemoteEngineError::Other("SHM buffer missing".to_string()))?
            .seg;
        let reply = self
            .conn
            .shm_get_image(
                xid,
                0,
                0,
                geom.width,
                geom.height,
                !0u32,
                u8::from(ImageFormat::Z_PIXMAP),
                seg,
                0,
            )
            .map_err(|e| RemoteEngineError::Unavailable(format!("shm_get_image request: {e}")))?
            .reply()
            .map_err(|e| RemoteEngineError::Unavailable(format!("shm_get_image reply: {e}")))?;
        let size = reply.size as usize;
        if size != need {
            return Err(RemoteEngineError::Other(format!(
                "shm_get_image size {size} != expected {need}"
            )));
        }
        let data = {
            let buf = self
                .buffer
                .as_ref()
                .ok_or_else(|| RemoteEngineError::Other("SHM buffer missing".to_string()))?;
            if size > buf.map.len() {
                return Err(RemoteEngineError::Other(
                    "shm_get_image size exceeds mapping".to_string(),
                ));
            }
            buf.map[..size].to_vec()
        };
        let decoder = self
            .pixels
            .decoder(&self.conn, xid, w, h, reply.depth, reply.visual)?;
        Ok(RawX11Frame {
            data,
            w,
            h,
            decoder,
        })
    }
}

fn xshm_state() -> &'static Mutex<XShmState> {
    static STATE: OnceLock<Mutex<XShmState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(XShmState::Uninit))
}

fn capture_via_xshm(display: &str, xid: u32) -> EngineResult<RgbaImage> {
    let raw = {
        let mut guard = xshm_state()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        match &*guard {
            XShmState::Unsupported {
                display: d,
                reason,
                retry_after,
            } if d == display && now < *retry_after => {
                return Err(RemoteEngineError::Unavailable(format!(
                    "MIT-SHM disabled for DISPLAY={display}: {reason}"
                )));
            }
            XShmState::Unsupported { .. } => {
                *guard = XShmState::Uninit;
            }
            XShmState::Ready(sess) if sess.display != display => {
                *guard = XShmState::Uninit;
            }
            _ => {}
        }

        if matches!(&*guard, XShmState::Uninit) {
            match XShmSession::connect(display.to_string()) {
                Ok(sess) => *guard = XShmState::Ready(Box::new(sess)),
                Err(err) => {
                    let reason = err.to_string();
                    *guard = XShmState::Unsupported {
                        display: display.to_string(),
                        reason: reason.clone(),
                        retry_after: Instant::now() + XSHM_INIT_RETRY_BACKOFF,
                    };
                    return Err(RemoteEngineError::Unavailable(reason));
                }
            }
        }

        let first = match &mut *guard {
            XShmState::Ready(sess) => sess.capture_raw(xid),
            _ => Err(RemoteEngineError::Other(
                "XShm state inconsistent".to_string(),
            )),
        };

        match first {
            Ok(frame) => frame,
            Err(first_err) => {
                // Reconnect once; never poison into Unsupported on transient capture errors.
                *guard = XShmState::Uninit;
                let mut retry_sess = XShmSession::connect(display.to_string()).map_err(|_| first_err)?;
                let second = retry_sess.capture_raw(xid);
                match second {
                    Ok(frame) => {
                        *guard = XShmState::Ready(Box::new(retry_sess));
                        frame
                    }
                    Err(second_err) => {
                        *guard = XShmState::Uninit;
                        return Err(second_err);
                    }
                }
            }
        }
    };
    decode_zpixmap_to_rgba(&raw.data, raw.w, raw.h, &raw.decoder)
}

// ── Plain XGetImage fallback ────────────────────────────────────────────────

fn capture_via_xgetimage(display: &str, xid: u32) -> EngineResult<RgbaImage> {
    let (conn, _) = RustConnection::connect(Some(display)).map_err(|e| {
        RemoteEngineError::Unavailable(format!("X11 connect for XGetImage failed: {e}"))
    })?;
    let pixels = PixelCatalog::from_setup(conn.setup());
    let geom = conn
        .get_geometry(xid)
        .map_err(|e| RemoteEngineError::Unavailable(format!("get_geometry request: {e}")))?
        .reply()
        .map_err(|e| RemoteEngineError::Unavailable(format!("get_geometry reply: {e}")))?;
    let w = u32::from(geom.width);
    let h = u32::from(geom.height);
    let _ = pixels.packed_layout(w, h, geom.depth)?;
    let reply = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            xid,
            0,
            0,
            geom.width,
            geom.height,
            !0u32,
        )
        .map_err(|e| RemoteEngineError::Unavailable(format!("get_image request: {e}")))?
        .reply()
        .map_err(|e| RemoteEngineError::Unavailable(format!("get_image reply: {e}")))?;
    let decoder = pixels.decoder(&conn, xid, w, h, reply.depth, reply.visual)?;
    decode_zpixmap_to_rgba(&reply.data, w, h, &decoder)
}

// ── Bounded ImageMagick `import` last resort ────────────────────────────────

fn capture_via_import(xid: u32) -> EngineResult<RgbaImage> {
    let Some(import_bin) = find_binary_on_path("import") else {
        return Err(RemoteEngineError::Unavailable(
            "`import` binary is not installed on PATH".to_string(),
        ));
    };
    let mut cmd = Command::new(import_bin);
    cmd.args(["-window", &xid.to_string(), "png:-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd.process_group(0);

    let mut child = cmd.spawn().map_err(|e| {
        RemoteEngineError::Unavailable(format!("failed to spawn ImageMagick import: {e}"))
    })?;
    let stdout_handle = child.stdout.take().map(|reader| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = reader.take(MAX_IMPORT_BYTES).read_to_end(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|reader| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = reader.take(16 * 1024).read_to_end(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + IMPORT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let pid = child.id() as libc::pid_t;
                    if pid > 0 {
                        unsafe {
                            let _ = libc::kill(-pid, libc::SIGKILL);
                        }
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(RemoteEngineError::Timeout(
                        "ImageMagick import timed out after 5s and was killed".to_string(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(RemoteEngineError::Io(err));
            }
        }
    };

    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    if !status.success() || stdout_bytes.is_empty() {
        let msg = String::from_utf8_lossy(&stderr_bytes);
        return Err(RemoteEngineError::Unavailable(format!(
            "ImageMagick import exited {status}: {}",
            msg.trim()
        )));
    }
    image::load_from_memory(&stdout_bytes)
        .map(|img| img.to_rgba8())
        .map_err(|e| RemoteEngineError::Other(format!("failed to decode import PNG: {e}")))
}

/// Honestly probes the active Linux single-window streaming backend (X11 XComposite/MIT-SHM
/// vs Wayland PipeWire portal availability).
pub fn probe_linux_window_stream_backend() -> (&'static str, bool, Option<String>) {
    let display = current_display();
    let has_wayland = non_empty_env("WAYLAND_DISPLAY").is_some()
        || non_empty_env("HYPRLAND_INSTANCE_SIGNATURE").is_some()
        || non_empty_env("XDG_SESSION_TYPE")
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("wayland"));

    if !display.is_empty() {
        if let Ok((conn, _)) = RustConnection::connect(Some(&display)) {
            let has_composite = conn
                .query_extension(b"Composite")
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|r| r.present);
            let has_shm = conn
                .shm_query_version()
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some();
            if has_composite && has_shm {
                return ("linux_x11_xcomposite_shm", true, None);
            }
            if has_shm {
                return (
                    "linux_x11_shm_getimage",
                    true,
                    Some(
                        "X11 MIT-SHM active without XComposite extension; occluded windows may require visibility"
                            .to_string(),
                    ),
                );
            }
            return (
                "linux_x11_xgetimage",
                true,
                Some("X11 XGetImage active without MIT-SHM/XComposite".to_string()),
            );
        }
    }

    if has_wayland {
        let pipewire_present = find_binary_on_path("pw-cli").is_some()
            || find_binary_on_path("pipewire").is_some();
        let detail = if pipewire_present {
            "Wayland PipeWire detected, but single-window capture requires an interactive xdg-desktop-portal ScreenCast session"
        } else {
            "Wayland session detected without PipeWire/xdg-desktop-portal ScreenCast session; arbitrary single-window capture is blocked by Wayland security model"
        };
        return ("linux_wayland_pipewire_portal_required", false, Some(detail.to_string()));
    }

    (
        "linux_no_display",
        false,
        Some("no active X11 DISPLAY or Wayland compositor detected".to_string()),
    )
}

/// Validates a Wayland `org.freedesktop.portal.ScreenCast` source bitmask under Private mode
/// (strictly refusing Monitor or Virtual sources when `private_mode` is true).
pub fn validate_wayland_private_source(private_mode: bool, portal_source_bit: u32) -> EngineResult<()> {
    let source = crate::platform_guards::WaylandSourceType::from_portal_bit(portal_source_bit);
    crate::platform_guards::WaylandPrivateSourceCheck::validate(private_mode, source)
        .map_err(RemoteEngineError::PermissionDenied)
}

/// Captures an X11 window in Private mode while enforcing:
/// 1. `ProcessIdentity::is_same_process_alive()` BEFORE and AFTER capture (preventing PID reuse).
/// 2. `CompositePaintTracker::snapshot_generation` + post-read `keep_painted` check so newly
///    mapped/resized Composite-redirected pixmaps can never leak foreign screen pixels.
/// 3. Optional black-masking of `sensitive_rects` (e.g. AT-SPI password fields).
pub fn capture_window_private_guarded_rgba(
    window_id: u64,
    identity: &crate::input_arbiter::ProcessIdentity,
    paint_tracker: &crate::platform_guards::CompositePaintTracker,
    sensitive_rects: &[[i32; 4]],
) -> EngineResult<RgbaImage> {
    if !identity.is_same_process_alive() {
        return Err(RemoteEngineError::Preempted(format!(
            "Linux private-mode target pid={} exited or was reused before capture",
            identity.pid
        )));
    }
    let xid = u32::try_from(window_id).map_err(|_| {
        RemoteEngineError::InvalidArgument(format!("window_id {window_id} exceeds X11 u32 XID"))
    })?;
    let pre_gen = paint_tracker.snapshot_generation(xid).ok_or_else(|| {
        RemoteEngineError::background_refusal(
            "composite_window_unpainted",
            format!("X11 window 0x{xid:x} is not yet fully painted after map/resize"),
            None,
        )
    })?;
    let mut img = capture_window_rgba_by_id(window_id)?;
    if !paint_tracker.keep_painted(xid, pre_gen) {
        return Err(RemoteEngineError::background_refusal(
            "composite_window_raced_resize",
            format!("X11 window 0x{xid:x} resized or unmapped during pixmap read; discarding frame"),
            None,
        ));
    }
    if !identity.is_same_process_alive() {
        return Err(RemoteEngineError::Preempted(format!(
            "Linux private-mode target pid={} exited or was reused during capture",
            identity.pid
        )));
    }
    if !sensitive_rects.is_empty() {
        let (w, h) = img.dimensions();
        crate::platform_guards::mask_rgba_sensitive_rects(img.as_mut(), w, h, sensitive_rects);
    }
    Ok(img)
}
