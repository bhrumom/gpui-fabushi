//! Custom JSON theme validator and CSS-injection guard (zero GPUI dependency).

use std::fs;
use std::path::Path;

use super::tokens::{
    AppThemePalette, OpenBotColorScheme, OpenBotThemeColors, ThemePaletteError,
};

pub const THEME_PALETTE_DIRECTORY: &str = "themes";
pub const APPEARANCE_PREFERENCE_FILE_NAME: &str = "openbot-appearance-preference-v1.json";
pub const MAX_PALETTE_FILE_BYTES: usize = 65_536;
pub const MAX_PALETTE_FILES: usize = 32;
pub const THEME_WATCHER_DEBOUNCE_MS: u64 = 40;

pub fn is_valid_palette_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

pub fn palette_id_from_file_name(file_name: &str) -> Option<&str> {
    let stem = file_name.strip_suffix(".json")?;
    is_valid_palette_id(stem).then_some(stem)
}

pub fn is_valid_palette_name(name: &str) -> bool {
    if name.trim() != name {
        return false;
    }
    let u16_len: usize = name.chars().map(char::len_utf16).sum();
    if !(1..=64).contains(&u16_len) {
        return false;
    }
    !name.chars().any(char::is_control)
}

pub fn is_css_injection_like(value: &str) -> bool {
    if value
        .chars()
        .any(|c| c.is_control() || matches!(c, ';' | '{' | '}' | '<' | '>' | '\\' | '(' | ')'))
    {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    lower.contains("url(")
        || lower.contains("var(")
        || lower.contains("expression(")
        || lower.contains("calc(")
        || lower.contains("/*")
        || lower.contains("*/")
        || lower.contains("@import")
        || lower.contains("background:")
}

pub fn validate_palette_hex_color(key: &str, value: &str) -> Result<String, ThemePaletteError> {
    let bytes = value.as_bytes();
    if (bytes.len() == 7 || bytes.len() == 9)
        && bytes[0] == b'#'
        && bytes[1..].iter().all(u8::is_ascii_hexdigit)
    {
        return Ok(value.to_string());
    }
    if is_css_injection_like(value) {
        return Err(ThemePaletteError::CssInjectionAttempt(format!(
            "CSS injection rejected for colors.{key}: {value}"
        )));
    }
    Err(ThemePaletteError::InvalidColor(format!(
        "invalid hex color for colors.{key} (expected #RRGGBB or #RRGGBBAA): {value}"
    )))
}

pub fn validate_chat_background_hex(value: &str) -> Result<String, ThemePaletteError> {
    let bytes = value.as_bytes();
    if bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit) {
        return Ok(value.to_string());
    }
    if is_css_injection_like(value) {
        return Err(ThemePaletteError::CssInjectionAttempt(format!(
            "CSS injection rejected in chat background color: {value}"
        )));
    }
    Err(ThemePaletteError::InvalidColor(format!(
        "expected #RRGGBB chat background color, got: {value}"
    )))
}

pub fn parse_theme_palette_json_str(
    id: &str,
    json: &str,
) -> Result<AppThemePalette, ThemePaletteError> {
    if !is_valid_palette_id(id) {
        return Err(ThemePaletteError::InvalidPaletteId(format!(
            "palette id '{id}' does not match ^[a-z0-9][a-z0-9-]{{0,63}}$"
        )));
    }
    if json.len() > MAX_PALETTE_FILE_BYTES {
        return Err(ThemePaletteError::OversizedFile(format!(
            "palette '{id}' exceeds {MAX_PALETTE_FILE_BYTES} bytes ({} bytes)",
            json.len()
        )));
    }

    let root: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| ThemePaletteError::InvalidJson(format!("palette '{id}': {e}")))?;
    let Some(obj) = root.as_object() else {
        return Err(ThemePaletteError::InvalidJson(format!(
            "palette '{id}' root must be a JSON object"
        )));
    };

    let Some(name_raw) = obj.get("name").and_then(serde_json::Value::as_str) else {
        return Err(ThemePaletteError::InvalidName(format!(
            "palette '{id}' is missing string field 'name'"
        )));
    };
    if !is_valid_palette_name(name_raw) {
        return Err(ThemePaletteError::InvalidName(format!(
            "palette '{id}' has invalid name (must be trimmed, 1..=64 UTF-16 units, control-free)"
        )));
    }

    let Some(appearance_raw) = obj.get("appearance").and_then(serde_json::Value::as_str) else {
        return Err(ThemePaletteError::InvalidAppearance(format!(
            "palette '{id}' is missing string field 'appearance'"
        )));
    };
    let Some(scheme) = OpenBotColorScheme::parse(appearance_raw) else {
        return Err(ThemePaletteError::InvalidAppearance(format!(
            "palette '{id}' appearance must be 'light' or 'dark', got '{appearance_raw}'"
        )));
    };

    let Some(colors_obj) = obj.get("colors").and_then(serde_json::Value::as_object) else {
        return Err(ThemePaletteError::InvalidColor(format!(
            "palette '{id}' is missing object field 'colors'"
        )));
    };

    let read_color = |key: &str| -> Result<String, ThemePaletteError> {
        let Some(val) = colors_obj.get(key).and_then(serde_json::Value::as_str) else {
            return Err(ThemePaletteError::InvalidColor(format!(
                "palette '{id}' is missing string field colors.{key}"
            )));
        };
        validate_palette_hex_color(key, val)
    };

    let colors = OpenBotThemeColors {
        canvas: read_color("canvas")?,
        frame: read_color("frame")?,
        sidebar: read_color("sidebar")?,
        surface: read_color("surface")?,
        text: read_color("text")?,
        text_muted: read_color("textMuted")?,
        border: read_color("border")?,
        accent: read_color("accent")?,
        accent_foreground: read_color("accentForeground")?,
        success: read_color("success")?,
        warning: read_color("warning")?,
        danger: read_color("danger")?,
    };

    Ok(AppThemePalette {
        id: id.to_string(),
        name: name_raw.to_string(),
        scheme,
        colors,
    })
}

pub fn read_theme_palette_file(path: &Path) -> Result<AppThemePalette, ThemePaletteError> {
    let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
        return Err(ThemePaletteError::InvalidPaletteId(format!(
            "non-UTF8 or missing filename: {}",
            path.display()
        )));
    };
    let Some(id) = palette_id_from_file_name(file_name) else {
        return Err(ThemePaletteError::InvalidPaletteId(format!(
            "invalid theme filename '{file_name}' (expected <id>.json matching ^[a-z0-9][a-z0-9-]{{0,63}}$)"
        )));
    };

    let meta = fs::metadata(path).map_err(|e| ThemePaletteError::Io(e.to_string()))?;
    if !meta.is_file() {
        return Err(ThemePaletteError::Io(format!(
            "theme path is not a regular file: {}",
            path.display()
        )));
    }
    if meta.len() > MAX_PALETTE_FILE_BYTES as u64 {
        return Err(ThemePaletteError::OversizedFile(format!(
            "{} is {} bytes (max {MAX_PALETTE_FILE_BYTES})",
            path.display(),
            meta.len()
        )));
    }

    let bytes = fs::read(path).map_err(|e| ThemePaletteError::Io(e.to_string()))?;
    if bytes.len() > MAX_PALETTE_FILE_BYTES {
        return Err(ThemePaletteError::OversizedFile(format!(
            "{} is {} bytes (max {MAX_PALETTE_FILE_BYTES})",
            path.display(),
            bytes.len()
        )));
    }
    let text = String::from_utf8(bytes).map_err(|e| {
        ThemePaletteError::InvalidJson(format!("invalid UTF-8 in {file_name}: {e}"))
    })?;

    parse_theme_palette_json_str(id, &text)
}

pub fn read_theme_palettes_dir(dir: &Path) -> Vec<AppThemePalette> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|name| palette_id_from_file_name(&name).map(str::to_string))
        .collect();
    ids.sort();
    ids.dedup();
    ids.truncate(MAX_PALETTE_FILES);

    let mut valid = Vec::with_capacity(ids.len());
    for id in ids {
        let candidate = dir.join(format!("{id}.json"));
        if let Ok(palette) = read_theme_palette_file(&candidate) {
            valid.push(palette);
        }
    }
    valid
}
