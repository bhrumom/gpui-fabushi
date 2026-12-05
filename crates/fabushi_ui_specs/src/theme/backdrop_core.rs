//! Pure-Rust procedural pixel-art `ChatBackdrop` core rasterizer (zero GPUI dependency).

use serde::{Deserialize, Serialize};

use super::backdrop_coast_b::paint_coast;
use super::backdrop_scenes::{
    paint_fireflies, paint_jellyfish, paint_pond, paint_snowfall, paint_sunset,
};
use super::tokens::OpenBotColorScheme;

pub const BACKDROP_CELL_PX: u32 = 6;
pub const BACKDROP_STILL_TIME: f64 = 42.0;
pub const BACKDROP_CALM_CENTER_ALPHA: f64 = 0.55;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatBackdropScene {
    Pond,
    Jellyfish,
    Sunset,
    Snowfall,
    Fireflies,
    Coast,
}

impl ChatBackdropScene {
    pub const fn canonical_str(self) -> &'static str {
        match self {
            Self::Pond => "pond",
            Self::Jellyfish => "jellyfish",
            Self::Sunset => "sunset",
            Self::Snowfall => "snowfall",
            Self::Fireflies => "fireflies",
            Self::Coast => "coast",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Pond => "Koi pond",
            Self::Jellyfish => "Jellyfish",
            Self::Sunset => "Retro sunset",
            Self::Snowfall => "Snowfall",
            Self::Fireflies => "Fireflies",
            Self::Coast => "Neon coast",
        }
    }

    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::Pond => "settings.chatBackdrop.pond",
            Self::Jellyfish => "settings.chatBackdrop.jellyfish",
            Self::Sunset => "settings.chatBackdrop.sunset",
            Self::Snowfall => "settings.chatBackdrop.snowfall",
            Self::Fireflies => "settings.chatBackdrop.fireflies",
            Self::Coast => "settings.chatBackdrop.coast",
        }
    }

    pub const fn base_hex(self, scheme: OpenBotColorScheme) -> &'static str {
        match (self, scheme) {
            (Self::Pond, OpenBotColorScheme::Light) => "#e8f6f3",
            (Self::Pond, OpenBotColorScheme::Dark) => "#0f2426",
            (Self::Jellyfish, OpenBotColorScheme::Light) => "#ebf3fa",
            (Self::Jellyfish, OpenBotColorScheme::Dark) => "#0e1a2b",
            (Self::Sunset, OpenBotColorScheme::Light) => "#fbf0f3",
            (Self::Sunset, OpenBotColorScheme::Dark) => "#1d1528",
            (Self::Snowfall, OpenBotColorScheme::Light) => "#eef3f7",
            (Self::Snowfall, OpenBotColorScheme::Dark) => "#111a26",
            (Self::Fireflies, OpenBotColorScheme::Light) => "#f2f5ea",
            (Self::Fireflies, OpenBotColorScheme::Dark) => "#121a14",
            (Self::Coast, OpenBotColorScheme::Light) => "#fdf0ec",
            (Self::Coast, OpenBotColorScheme::Dark) => "#1a1030",
        }
    }

    pub fn parse_canonical(raw: &str) -> Option<Self> {
        match raw.trim() {
            "pond" => Some(Self::Pond),
            "jellyfish" => Some(Self::Jellyfish),
            "sunset" => Some(Self::Sunset),
            "snowfall" => Some(Self::Snowfall),
            "fireflies" => Some(Self::Fireflies),
            "coast" => Some(Self::Coast),
            _ => None,
        }
    }

    /// Parses canonical scene names and CLI aliases, returning `(canonical_enum, requested_alias)`.
    pub fn parse_with_alias(raw: &str) -> Option<(Self, &'static str)> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pond" => Some((Self::Pond, "pond")),
            "jellyfish" => Some((Self::Jellyfish, "jellyfish")),
            "forest" => Some((Self::Jellyfish, "forest")),
            "sunset" => Some((Self::Sunset, "sunset")),
            "city" => Some((Self::Sunset, "city")),
            "snowfall" => Some((Self::Snowfall, "snowfall")),
            "snow" => Some((Self::Snowfall, "snow")),
            "fireflies" => Some((Self::Fireflies, "fireflies")),
            "desert" => Some((Self::Fireflies, "desert")),
            "coast" => Some((Self::Coast, "coast")),
            _ => None,
        }
    }
}

pub const KOI_FRAMES: [[&str; 5]; 2] = [
    [
        "T....FF.....",
        "TT.BBOOWWO..",
        ".TBOOWWOOEOO",
        "TT.BOOOWWO..",
        "T....FF.....",
    ],
    [
        "............",
        "TT.BBOOWWO..",
        "TTBOOWWOOEOO",
        "TT.BOOOWWO..",
        "......FF....",
    ],
];

pub const JELLY_FRAMES: [[&str; 4]; 2] = [
    ["..XXX..", ".XXXXX.", "XXHXXXX", "X.X.X.X"],
    ["..XXX..", ".XXXXX.", ".XHXXX.", ".X.X.X."],
];

pub const COAST_CAR: [&str; 4] = [
    "...RRRRR....",
    "..RWWRWWR...",
    "LRRRRRRRRRRH",
    ".KK.....KK..",
];
pub const POLICE_CAR: [&str; 5] = [
    "....AB......",
    "...WWWWW....",
    "..WGGWGGW...",
    "LKKKWWWKKKKH",
    ".TT.....TT..",
];
pub const HELI_ROTOR: [&str; 2] = ["RRRRRRRRRRRR.", "...RRRRRR...."];
pub const HELI_BODY: [&str; 6] = [
    "......M......",
    "...BBBBB.....",
    "..GBBBBBBBBBB",
    "...BBBBB...BB",
    "...S...S.....",
    "..SSSSSSS....",
];
pub const SPEEDBOAT: [&str; 3] = ["....GW...", "PWWWWWWWW", ".WWWWWWW."];
pub const YACHT: [&str; 10] = [
    "..............M.............",
    ".............MMM............",
    "..........WWWWWWWW..........",
    ".........WGGGGGGGGW.........",
    "......WWWWWWWWWWWWWWW.......",
    ".....WGGGGGGGGGGGGGGGW......",
    "WWWWWWWWWWWWWWWWWWWWWWWWWWWW",
    "WPPPPPPPPPPPPPPPPPPPPPPPPPP.",
    ".HHHHHHHHHHHHHHHHHHHHHHHH...",
    "..HHHHHHHHHHHHHHHHHHHHHH....",
];
pub const FLAMINGO: [&str; 12] = [
    "..PPB", "..P..", ".P...", ".P...", "..P..", "PPPP.", "PPPPP", ".PPP.", "..L..", "..L..",
    "..L..", ".LL..",
];
pub const PARTY_COLORS: [&str; 5] = ["#ff4fb8", "#4ff0e0", "#ffd27a", "#ff7a3c", "#b08cff"];
pub const FLAMES: [&str; 3] = ["#ff3b1f", "#ff8a1f", "#ffd24a"];
pub const CHASE_SECONDS: f64 = 13.0;
pub const BURN_SECONDS: f64 = 9.0;
pub const ROAD_HEIGHT: i32 = 14;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChatBackdropFrame {
    pub scene: ChatBackdropScene,
    pub width: i32,
    pub height: i32,
    pub time: f64,
    pub dark: bool,
}

pub trait ChatBackdropCells {
    fn fill(&mut self, x: i32, y: i32, width: i32, height: i32, color: &str, alpha: f64);
}

pub fn hash(value: f64) -> f64 {
    let x = (value * 127.1 + 311.7).sin() * 43_758.545_3;
    x - x.floor()
}

pub fn wrap(value: f64, size: f64) -> f64 {
    if size == 0.0 {
        0.0
    } else {
        ((value % size) + size) % size
    }
}

pub fn js_round(value: f64) -> i32 {
    (value + 0.5).floor() as i32
}

pub fn cell<C: ChatBackdropCells + ?Sized>(cells: &mut C, x: f64, y: f64, color: &str, alpha: f64) {
    cells.fill(js_round(x), js_round(y), 1, 1, color, alpha);
}

pub fn disc<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    cx: f64,
    cy: f64,
    radius: f64,
    color: &str,
    alpha: f64,
) {
    let r = radius.ceil() as i32;
    let r_sq = radius * radius;
    for dy in -r..=r {
        for dx in -r..=r {
            if ((dx * dx + dy * dy) as f64) <= r_sq {
                cells.fill(
                    js_round(cx + dx as f64),
                    js_round(cy + dy as f64),
                    1,
                    1,
                    color,
                    alpha,
                );
            }
        }
    }
}

pub fn sprite<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    rows: &[&str],
    x: f64,
    y: f64,
    colors: &[(char, &str)],
    flip: bool,
    alpha: f64,
) {
    let left = js_round(x);
    let top = js_round(y);
    for (row_index, row) in rows.iter().enumerate() {
        let row_bytes = row.as_bytes();
        let row_len = row_bytes.len() as i32;
        for (col_idx, &ch_byte) in row_bytes.iter().enumerate() {
            let ch = ch_byte as char;
            let Some((_, color)) = colors.iter().find(|(k, _)| *k == ch) else {
                continue;
            };
            let col = col_idx as i32;
            let gx = left + if flip { row_len - 1 - col } else { col };
            cells.fill(gx, top + row_index as i32, 1, 1, color, alpha);
        }
    }
}

pub fn line<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    color: &str,
    alpha: f64,
) {
    let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1.0);
    let mut step = 0_i32;
    while (step as f64) <= steps {
        let ratio = (step as f64) / steps;
        cell(
            cells,
            x0 + (x1 - x0) * ratio,
            y0 + (y1 - y0) * ratio,
            color,
            alpha,
        );
        step += 1;
    }
}

pub fn count_for(frame: &ChatBackdropFrame, cells_each: f64, min: usize, max: usize) -> usize {
    let area = (frame.width as f64) * (frame.height as f64);
    let rounded = js_round(area / cells_each).max(0) as usize;
    rounded.clamp(min, max)
}

pub fn twinkling_stars<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
    color: &str,
    top: f64,
    seed: f64,
) {
    let count = count_for(frame, 260.0, 12, 90);
    for index in 0..count {
        let idx = index as f64;
        let light =
            (frame.time * (0.6 + hash(seed + idx) * 1.4) + hash(seed + idx + 50.0) * 6.28).sin();
        cell(
            cells,
            hash(seed + idx + 100.0) * (frame.width as f64),
            hash(seed + idx + 200.0) * top,
            color,
            0.25 + 0.6 * light.max(0.0),
        );
    }
}

pub(crate) fn clamp01(value: f64) -> f64 {
    value.clamp(0.0, 1.0)
}

pub(crate) fn lerp(from: f64, to: f64, share: f64) -> f64 {
    from + (to - from) * share
}

pub(crate) fn rgb_mix(from: [u8; 3], to: [u8; 3], share: f64) -> String {
    let amount = clamp01(share);
    let r = js_round(from[0] as f64 + (to[0] as f64 - from[0] as f64) * amount).clamp(0, 255);
    let g = js_round(from[1] as f64 + (to[1] as f64 - from[1] as f64) * amount).clamp(0, 255);
    let b = js_round(from[2] as f64 + (to[2] as f64 - from[2] as f64) * amount).clamp(0, 255);
    format!("rgb({r} {g} {b})")
}


pub fn paint_chat_backdrop_scene<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
) {
    let scheme = if frame.dark {
        OpenBotColorScheme::Dark
    } else {
        OpenBotColorScheme::Light
    };
    cells.fill(
        0,
        0,
        frame.width,
        frame.height,
        frame.scene.base_hex(scheme),
        1.0,
    );
    match frame.scene {
        ChatBackdropScene::Pond => paint_pond(cells, frame),
        ChatBackdropScene::Jellyfish => paint_jellyfish(cells, frame),
        ChatBackdropScene::Sunset => paint_sunset(cells, frame),
        ChatBackdropScene::Snowfall => paint_snowfall(cells, frame),
        ChatBackdropScene::Fireflies => paint_fireflies(cells, frame),
        ChatBackdropScene::Coast => paint_coast(cells, frame),
    }
}

/// Evaluates the 4-stop horizontal `CALM_CENTER = 0.55` overlay alpha (`0 -> 0.30 -> 0.62 -> 0.90 -> 1.0`).
pub fn calm_center_alpha_at(u: f64) -> f64 {
    let t = clamp01(u);
    let stop_alpha = if t <= 0.30 || t >= 0.90 {
        0.0
    } else if t <= 0.62 {
        (t - 0.30) / 0.32
    } else {
        (0.90 - t) / 0.28
    };
    BACKDROP_CALM_CENTER_ALPHA * stop_alpha
}

pub(crate) fn parse_backdrop_css_color(raw: &str) -> Option<[u8; 4]> {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix('#') {
        return match hex.len() {
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some([r, g, b, 255])
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                Some([r, g, b, a])
            }
            _ => None,
        };
    }
    let body = s
        .strip_prefix("rgba(")
        .or_else(|| s.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<&str> = body
        .split(|ch: char| ch == ',' || ch.is_ascii_whitespace() || ch == '/')
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() < 3 {
        return None;
    }
    let r = parts[0].parse::<f64>().ok()?.round().clamp(0.0, 255.0) as u8;
    let g = parts[1].parse::<f64>().ok()?.round().clamp(0.0, 255.0) as u8;
    let b = parts[2].parse::<f64>().ok()?.round().clamp(0.0, 255.0) as u8;
    let a = if let Some(alpha_str) = parts.get(3) {
        (alpha_str.parse::<f64>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u8
    } else {
        255
    };
    Some([r, g, b, a])
}

struct RasterCanvas {
    width: i32,
    height: i32,
    rgba_pixels: Vec<u8>,
    base_filled: bool,
    draw_cells: usize,
}

impl RasterCanvas {
    fn new(width: u32, height: u32) -> Self {
        let len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        Self {
            width: width as i32,
            height: height as i32,
            rgba_pixels: vec![0_u8; len],
            base_filled: false,
            draw_cells: 0,
        }
    }

    fn blend_rect(&mut self, x: i32, y: i32, w: i32, h: i32, src: [u8; 4], alpha: f64) {
        if w <= 0 || h <= 0 || !alpha.is_finite() || alpha <= 0.0 {
            return;
        }
        let eff_a = (src[3] as f64 / 255.0) * alpha.clamp(0.0, 1.0);
        if eff_a <= 0.0 {
            return;
        }
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = x.saturating_add(w).min(self.width);
        let y1 = y.saturating_add(h).min(self.height);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stride = (self.width as usize) * 4;
        if eff_a >= 0.999_9 {
            let opaque = [src[0], src[1], src[2], 255];
            for py in y0..y1 {
                let row_off = (py as usize) * stride;
                for px_i in x0..x1 {
                    let off = row_off + (px_i as usize) * 4;
                    self.rgba_pixels[off..off + 4].copy_from_slice(&opaque);
                }
            }
            return;
        }
        let inv_a = 1.0 - eff_a;
        let sr = (src[0] as f64) * eff_a;
        let sg = (src[1] as f64) * eff_a;
        let sb = (src[2] as f64) * eff_a;
        for py in y0..y1 {
            let row_off = (py as usize) * stride;
            for px_i in x0..x1 {
                let off = row_off + (px_i as usize) * 4;
                let dr = self.rgba_pixels[off] as f64;
                let dg = self.rgba_pixels[off + 1] as f64;
                let db = self.rgba_pixels[off + 2] as f64;
                let da = self.rgba_pixels[off + 3] as f64 / 255.0;
                let out_a = eff_a + da * inv_a;
                if out_a > 0.0 {
                    self.rgba_pixels[off] = ((sr + dr * da * inv_a) / out_a + 0.5)
                        .floor()
                        .clamp(0.0, 255.0) as u8;
                    self.rgba_pixels[off + 1] = ((sg + dg * da * inv_a) / out_a + 0.5)
                        .floor()
                        .clamp(0.0, 255.0) as u8;
                    self.rgba_pixels[off + 2] = ((sb + db * da * inv_a) / out_a + 0.5)
                        .floor()
                        .clamp(0.0, 255.0) as u8;
                    self.rgba_pixels[off + 3] =
                        (out_a * 255.0 + 0.5).floor().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    fn apply_calm_center(&mut self, base_hex: &str) {
        let Some(base_rgb) = parse_backdrop_css_color(base_hex) else {
            return;
        };
        let w = self.width.max(1);
        for gx in 0..self.width {
            let u = if w >= 6 {
                (gx as f64 + 0.5) / (w as f64)
            } else {
                (gx as f64) / ((w - 1).max(1) as f64)
            };
            let a = calm_center_alpha_at(u);
            if a > 0.0 {
                self.blend_rect(gx, 0, 1, self.height, base_rgb, a);
            }
        }
    }
}

impl ChatBackdropCells for RasterCanvas {
    fn fill(&mut self, x: i32, y: i32, width: i32, height: i32, color: &str, alpha: f64) {
        let Some(parsed) = parse_backdrop_css_color(color) else {
            return;
        };
        if !self.base_filled && x == 0 && y == 0 && width == self.width && height == self.height {
            self.base_filled = true;
        } else if width > 0 && height > 0 && alpha.is_finite() && alpha > 0.0 {
            self.draw_cells = self.draw_cells.saturating_add(1);
        }
        self.blend_rect(x, y, width, height, parsed, alpha);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatBackdropRaster {
    pub scene: ChatBackdropScene,
    pub scheme: OpenBotColorScheme,
    pub grid_w: u32,
    pub grid_h: u32,
    pub cell_px: u32,
    pub base_hex: &'static str,
    pub calm_center_alpha: f64,
    pub animated: bool,
    pub time_sec: f64,
    pub draw_cells: usize,
    pub rgba_pixels: Vec<u8>,
}

pub fn rasterize_chat_backdrop(
    scene: ChatBackdropScene,
    scheme: OpenBotColorScheme,
    viewport_w_px: u32,
    viewport_h_px: u32,
    elapsed_sec: f64,
    reduced_motion: bool,
) -> ChatBackdropRaster {
    let grid_w = ((viewport_w_px.max(1) as f64) / (BACKDROP_CELL_PX as f64))
        .ceil()
        .max(1.0) as u32;
    let grid_h = ((viewport_h_px.max(1) as f64) / (BACKDROP_CELL_PX as f64))
        .ceil()
        .max(1.0) as u32;
    let time_sec = if reduced_motion {
        BACKDROP_STILL_TIME
    } else if elapsed_sec.is_finite() && elapsed_sec >= 0.0 {
        elapsed_sec
    } else {
        0.0
    };
    let base_hex = scene.base_hex(scheme);
    let frame = ChatBackdropFrame {
        scene,
        width: grid_w as i32,
        height: grid_h as i32,
        time: time_sec,
        dark: scheme == OpenBotColorScheme::Dark,
    };
    let mut canvas_buf = RasterCanvas::new(grid_w, grid_h);
    paint_chat_backdrop_scene(&mut canvas_buf, &frame);
    canvas_buf.apply_calm_center(base_hex);
    ChatBackdropRaster {
        scene,
        scheme,
        grid_w,
        grid_h,
        cell_px: BACKDROP_CELL_PX,
        base_hex,
        calm_center_alpha: BACKDROP_CALM_CENTER_ALPHA,
        animated: !reduced_motion,
        time_sec,
        draw_cells: canvas_buf.draw_cells,
        rgba_pixels: canvas_buf.rgba_pixels,
    }
}
