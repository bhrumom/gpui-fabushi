//! Pure-Rust OKLab readable chat background clamping and preset table (zero GPUI dependency).

use serde::{Deserialize, Serialize};

use super::tokens::{OpenBotColorScheme, ThemePaletteError, parse_hex_rgb_or_rgba};

/// Canonical chat color preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChatColorPreset {
    pub id: &'static str,
    pub hex: &'static str,
    pub light_swatch: &'static str,
    pub dark_swatch: &'static str,
}

pub const CHAT_COLOR_PRESETS: [ChatColorPreset; 11] = [
    ChatColorPreset {
        id: "red",
        hex: "#f75d59",
        light_swatch: "#ffefed",
        dark_swatch: "#311b19",
    },
    ChatColorPreset {
        id: "orange",
        hex: "#eb7007",
        light_swatch: "#fef0e9",
        dark_swatch: "#2f1d12",
    },
    ChatColorPreset {
        id: "yellow",
        hex: "#e5a50a",
        light_swatch: "#faf2e6",
        dark_swatch: "#2a200d",
    },
    ChatColorPreset {
        id: "green",
        hex: "#07b655",
        light_swatch: "#ebf7ed",
        dark_swatch: "#152619",
    },
    ChatColorPreset {
        id: "cyan",
        hex: "#0eafa2",
        light_swatch: "#e7f8f5",
        dark_swatch: "#0a2724",
    },
    ChatColorPreset {
        id: "sky",
        hex: "#06a8d3",
        light_swatch: "#e7f6fd",
        dark_swatch: "#0c252e",
    },
    ChatColorPreset {
        id: "blue",
        hex: "#4699fe",
        light_swatch: "#ecf4ff",
        dark_swatch: "#162232",
    },
    ChatColorPreset {
        id: "indigo",
        hex: "#8688ff",
        light_swatch: "#f1f2ff",
        dark_swatch: "#1e2032",
    },
    ChatColorPreset {
        id: "violet",
        hex: "#b474f4",
        light_swatch: "#f6f1fe",
        dark_swatch: "#251d2f",
    },
    ChatColorPreset {
        id: "magenta",
        hex: "#dc63c6",
        light_swatch: "#fceff8",
        dark_swatch: "#2c1b28",
    },
    ChatColorPreset {
        id: "pink",
        hex: "#f05b93",
        light_swatch: "#ffeff3",
        dark_swatch: "#2f1a21",
    },
];

pub fn find_chat_color_preset(id_or_hex: &str) -> Option<&'static ChatColorPreset> {
    let needle = id_or_hex.trim();
    CHAT_COLOR_PRESETS
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(needle) || p.hex.eq_ignore_ascii_case(needle))
}

#[inline]
fn srgb_channel_to_linear(channel: f64) -> f64 {
    if channel <= 0.04045 {
        channel / 12.92
    } else {
        ((channel + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_channel_to_gamma(channel: f64) -> f64 {
    let value = if channel <= 0.0031308 {
        channel * 12.92
    } else {
        1.055 * channel.max(0.0).powf(1.0 / 2.4) - 0.055
    };
    value.clamp(0.0, 1.0)
}

#[inline]
fn gamma_hex_byte(linear_ch: f64) -> u8 {
    (linear_channel_to_gamma(linear_ch) * 255.0 + 0.5).floor() as u8
}

fn srgb_u8_to_oklab(r_u8: u8, g_u8: u8, b_u8: u8) -> (f64, f64, f64) {
    let r = srgb_channel_to_linear(f64::from(r_u8) / 255.0);
    let g = srgb_channel_to_linear(f64::from(g_u8) / 255.0);
    let b = srgb_channel_to_linear(f64::from(b_u8) / 255.0);
    let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
    let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
    let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
    let lightness = 0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s;
    let a = 1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s;
    let b_axis = 0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s;
    (lightness, a, b_axis)
}

fn oklab_to_srgb_bytes(lightness: f64, a: f64, b_axis: f64) -> (u8, u8, u8) {
    let l2 = (lightness + 0.396_337_777_4 * a + 0.215_803_757_3 * b_axis).powi(3);
    let m2 = (lightness - 0.105_561_345_8 * a - 0.063_854_172_8 * b_axis).powi(3);
    let s2 = (lightness - 0.089_484_177_5 * a - 1.291_485_548 * b_axis).powi(3);
    let red = 4.076_741_662_1 * l2 - 3.307_711_591_3 * m2 + 0.230_969_929_2 * s2;
    let green = -1.268_438_004_6 * l2 + 2.609_757_401_1 * m2 - 0.341_319_396_5 * s2;
    let blue = -0.004_196_086_3 * l2 - 0.703_418_614_7 * m2 + 1.707_614_701 * s2;
    (
        gamma_hex_byte(red),
        gamma_hex_byte(green),
        gamma_hex_byte(blue),
    )
}

/// Computes the OKLab-clamped readable chat background color.
pub fn readable_chat_background(
    hex: &str,
    scheme: OpenBotColorScheme,
) -> Result<String, ThemePaletteError> {
    let validated = super::watcher_validate::validate_chat_background_hex(hex)?;
    let (r_u8, g_u8, b_u8, _) = parse_hex_rgb_or_rgba(&validated)?;
    let (lightness, a, b_axis) = srgb_u8_to_oklab(r_u8, g_u8, b_u8);
    let chroma = a.hypot(b_axis);
    let (next_lightness, next_chroma) = match scheme {
        OpenBotColorScheme::Light => (lightness.max(0.95), chroma.min(0.02)),
        OpenBotColorScheme::Dark => (lightness.min(0.30), chroma.min(0.05)),
    };
    let scale = if chroma == 0.0 {
        0.0
    } else {
        next_chroma / chroma
    };
    let (ro, go, bo) = oklab_to_srgb_bytes(next_lightness, a * scale, b_axis * scale);
    Ok(format!("#{ro:02x}{go:02x}{bo:02x}"))
}

/// Validates a custom font family name (trimmed, 1..=128 UTF-16 units, no control/CSS-special chars).
pub fn is_valid_app_font_family(value: &str) -> bool {
    if value.trim() != value {
        return false;
    }
    let u16_len: usize = value.chars().map(char::len_utf16).sum();
    if !(1..=128).contains(&u16_len) {
        return false;
    }
    !value
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '"' | '\\' | ';' | '{' | '}' | '<' | '>'))
}
