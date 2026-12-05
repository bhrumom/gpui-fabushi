//! 1:1 OpenBot Custom Avatar Image Normalizer & Animated WebP RIFF Muxer (`OB-F04`).
//! Mirrors `packages/ui/src/avatar-image.ts` and `packages/contracts/src/avatar-images.ts`.

use std::fmt;
use std::io::Cursor;

use crate::contracts::limits::AVATAR_IMAGE_LIMITS;
use base64::Engine as _;
use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::{AnimationDecoder, ImageFormat, RgbaImage};
use serde::{Deserialize, Serialize};

pub const OUTPUT_SIZES: [u32; 4] = [512, 448, 384, 320];
pub const OUTPUT_QUALITIES: [f64; 4] = [0.88, 0.82, 0.76, 0.70];
pub const ACCEPTED_SOURCE_MIMES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];
pub const MAX_SOURCE_DIMENSION: u32 = 16_384;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedAvatarOutput {
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub byte_length: usize,
    pub magic: String,
    pub animated: bool,
    pub frame_count: usize,
    pub bytes: Vec<u8>,
}

impl NormalizedAvatarOutput {
    pub fn to_data_url(&self) -> String {
        let encoded = base64::engine::general_purpose::STANDARD.encode(&self.bytes);
        format!("data:{};base64,{encoded}", self.mime)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AvatarNormalizeError {
    UnsupportedType {
        mime_hint: Option<String>,
        i18n: &'static str,
    },
    SourceTooLarge {
        byte_length: usize,
        limit: usize,
        i18n: &'static str,
    },
    DecodeFailed {
        detail: String,
        i18n: &'static str,
    },
    EncodeFailed {
        detail: String,
        i18n: &'static str,
    },
    OutputTooLarge {
        limit: usize,
        i18n: &'static str,
    },
    Io {
        detail: String,
        i18n: &'static str,
    },
}

impl AvatarNormalizeError {
    pub const fn i18n_key(&self) -> &'static str {
        match self {
            Self::UnsupportedType { i18n, .. }
            | Self::SourceTooLarge { i18n, .. }
            | Self::DecodeFailed { i18n, .. }
            | Self::EncodeFailed { i18n, .. }
            | Self::OutputTooLarge { i18n, .. }
            | Self::Io { i18n, .. } => i18n,
        }
    }
}

impl fmt::Display for AvatarNormalizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedType { mime_hint, i18n } => {
                write!(
                    f,
                    "{i18n}: invalid or unsupported avatar image format/mime ({mime_hint:?})"
                )
            }
            Self::SourceTooLarge {
                byte_length,
                limit,
                i18n,
            } => write!(
                f,
                "{i18n}: avatar source size {byte_length} bytes is too large (exceeds 10 MiB limit of {limit} bytes)"
            ),
            Self::DecodeFailed { detail, i18n } => {
                write!(f, "{i18n}: failed to decode avatar image: {detail}")
            }
            Self::EncodeFailed { detail, i18n } => {
                write!(f, "{i18n}: failed to encode WebP avatar: {detail}")
            }
            Self::OutputTooLarge { limit, i18n } => {
                write!(f, "{i18n}: normalized WebP exceeds {limit} bytes")
            }
            Self::Io { detail, i18n } => write!(f, "{i18n}: I/O error: {detail}"),
        }
    }
}

impl std::error::Error for AvatarNormalizeError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AvatarCropRect {
    pub source_x: u32,
    pub source_y: u32,
    pub source_size: u32,
}

/// Exact square center-crop matching `avatar-image.ts:avatarCrop` (`L124-L131`).
pub fn avatar_crop(width: u32, height: u32) -> AvatarCropRect {
    let source_size = width.min(height);
    AvatarCropRect {
        source_x: (width.saturating_sub(source_size)) / 2,
        source_y: (height.saturating_sub(source_size)) / 2,
        source_size,
    }
}

/// Detects extended WebP animation flag (`RIFF....WEBPVP8X` with `bytes[20] & 0x02 != 0`).
pub fn is_animated_webp(bytes: &[u8]) -> bool {
    bytes.len() >= 21
        && &bytes[0..4] == b"RIFF"
        && &bytes[8..16] == b"WEBPVP8X"
        && (bytes[20] & 0x02) != 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceFormat {
    Png,
    Jpeg,
    WebP,
    Gif,
}

pub(crate) fn detect_magic_format(bytes: &[u8]) -> Option<SourceFormat> {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(SourceFormat::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(SourceFormat::Jpeg)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(SourceFormat::WebP)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(SourceFormat::Gif)
    } else {
        None
    }
}

pub(crate) fn validate_source_format(
    bytes: &[u8],
    mime_hint: Option<&str>,
) -> Result<SourceFormat, AvatarNormalizeError> {
    if let Some(raw_hint) = mime_hint {
        let trimmed = raw_hint.trim().to_ascii_lowercase();
        if !trimmed.is_empty() && !ACCEPTED_SOURCE_MIMES.contains(&trimmed.as_str()) {
            return Err(AvatarNormalizeError::UnsupportedType {
                mime_hint: Some(raw_hint.to_string()),
                i18n: "app.avatar.type",
            });
        }
    }
    if bytes.is_empty() {
        return Err(AvatarNormalizeError::DecodeFailed {
            detail: "empty 0-byte truncated image payload".to_string(),
            i18n: "app.avatar.processFailed",
        });
    }
    if bytes.len() > AVATAR_IMAGE_LIMITS.source_bytes {
        return Err(AvatarNormalizeError::SourceTooLarge {
            byte_length: bytes.len(),
            limit: AVATAR_IMAGE_LIMITS.source_bytes,
            i18n: "app.avatar.size",
        });
    }
    if bytes.starts_with(b"RIFF") && !(bytes.len() >= 12 && &bytes[8..12] == b"WEBP") {
        return Err(AvatarNormalizeError::DecodeFailed {
            detail: "corrupt or malformed RIFF WEBP magic header".to_string(),
            i18n: "app.avatar.processFailed",
        });
    }
    detect_magic_format(bytes).ok_or_else(|| AvatarNormalizeError::UnsupportedType {
        mime_hint: mime_hint.map(str::to_string),
        i18n: "app.avatar.type",
    })
}

pub(crate) struct DecodedAnimFrame {
    pub(crate) image: RgbaImage,
    pub(crate) duration_ms: u32,
}

pub(crate) enum DecodedSource {
    Static(RgbaImage),
    Animated(Vec<DecodedAnimFrame>),
}

pub(crate) fn delay_to_ms(delay: image::Delay) -> u32 {
    let (numer, denom) = delay.numer_denom_ms();
    if denom == 0 {
        0
    } else {
        let num = u64::from(numer);
        let den = u64::from(denom);
        ((num.saturating_mul(2).saturating_add(den)) / (2 * den)).min(0xFF_FFFF) as u32
    }
}

pub(crate) fn check_dimensions(width: u32, height: u32) -> Result<(), AvatarNormalizeError> {
    if width == 0 || height == 0 || width > MAX_SOURCE_DIMENSION || height > MAX_SOURCE_DIMENSION {
        return Err(AvatarNormalizeError::DecodeFailed {
            detail: format!("invalid image dimensions {width}x{height}"),
            i18n: "app.avatar.processFailed",
        });
    }
    Ok(())
}

fn lzw_decompress_tolerant(min_code_size: u8, data: &[u8], max_pixels: usize) -> Vec<u8> {
    if !(1..=8).contains(&min_code_size) || max_pixels == 0 {
        return Vec::new();
    }
    let clear_code = 1u16 << min_code_size;
    let eoi_code = clear_code + 1;
    let mut code_size = u32::from(min_code_size) + 1;
    let mut dict: Vec<Vec<u8>> = (0..clear_code).map(|i| vec![i as u8]).collect();
    dict.push(Vec::new()); // clear
    dict.push(Vec::new()); // eoi

    let mut bit_pos = 0usize;
    let total_bits = data.len() * 8;
    let read_code = |pos: &mut usize, width: u32| -> Option<u16> {
        if *pos + (width as usize) > total_bits {
            return None;
        }
        let mut val = 0u32;
        for b in 0..width {
            let idx = *pos + (b as usize);
            if (data[idx / 8] & (1 << (idx % 8))) != 0 {
                val |= 1 << b;
            }
        }
        *pos += width as usize;
        Some(val as u16)
    };

    let mut out = Vec::with_capacity(max_pixels.min(65_536));
    let mut prev: Option<Vec<u8>> = None;
    while out.len() < max_pixels {
        let Some(code) = read_code(&mut bit_pos, code_size) else {
            break;
        };
        if code == clear_code {
            dict.truncate(usize::from(eoi_code) + 1);
            code_size = u32::from(min_code_size) + 1;
            prev = None;
            continue;
        }
        if code == eoi_code {
            break;
        }
        let entry = if (usize::from(code)) < dict.len() {
            dict[usize::from(code)].clone()
        } else if usize::from(code) == dict.len()
            && let Some(ref p) = prev
            && !p.is_empty()
        {
            let mut e = p.clone();
            e.push(p[0]);
            e
        } else {
            break;
        };
        let take = entry.len().min(max_pixels - out.len());
        out.extend_from_slice(&entry[..take]);
        if let Some(p) = prev
            && !entry.is_empty()
            && dict.len() < 4096
        {
            let mut next_seq = p;
            next_seq.push(entry[0]);
            dict.push(next_seq);
            if dict.len() == (1usize << code_size) && code_size < 12 {
                code_size += 1;
            }
        }
        prev = Some(entry);
    }
    out
}

fn decode_gif_tolerant(bytes: &[u8]) -> Result<DecodedSource, AvatarNormalizeError> {
    if bytes.len() < 13 || (!bytes.starts_with(b"GIF87a") && !bytes.starts_with(b"GIF89a")) {
        return Err(AvatarNormalizeError::DecodeFailed {
            detail: "invalid GIF header".to_string(),
            i18n: "app.avatar.processFailed",
        });
    }
    let screen_w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
    let screen_h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
    check_dimensions(screen_w, screen_h)?;
    let packed = bytes[10];
    let bg_idx = usize::from(bytes[11]);
    let mut pos = 13usize;
    let gct: Vec<[u8; 3]> = if (packed & 0x80) != 0 {
        let count = 1usize << ((packed & 0x07) + 1);
        let need = count * 3;
        if pos + need > bytes.len() {
            return Err(AvatarNormalizeError::DecodeFailed {
                detail: "truncated GIF global color table".to_string(),
                i18n: "app.avatar.processFailed",
            });
        }
        let tbl = bytes[pos..pos + need]
            .chunks_exact(3)
            .map(|c| [c[0], c[1], c[2]])
            .collect();
        pos += need;
        tbl
    } else {
        Vec::new()
    };

    let bg_rgba = gct
        .get(bg_idx)
        .map_or(image::Rgba([0, 0, 0, 0]), |&[r, g, b]| {
            image::Rgba([r, g, b, 255])
        });
    let mut canvas = RgbaImage::from_pixel(screen_w, screen_h, bg_rgba);
    let mut frames = Vec::new();
    let mut gce_delay_ms = 80u32;
    let mut gce_trans: Option<u8> = None;

    while pos < bytes.len() {
        match bytes[pos] {
            0x3B => break,
            0x21 => {
                if pos + 2 > bytes.len() {
                    break;
                }
                let ext = bytes[pos + 1];
                pos += 2;
                let mut first_sub: Option<&[u8]> = None;
                while pos < bytes.len() {
                    let blen = usize::from(bytes[pos]);
                    pos += 1;
                    if blen == 0 || pos + blen > bytes.len() {
                        break;
                    }
                    if first_sub.is_none() {
                        first_sub = Some(&bytes[pos..pos + blen]);
                    }
                    pos += blen;
                }
                if ext == 0xF9
                    && let Some(sub) = first_sub
                    && sub.len() >= 4
                {
                    let delay_cs = u16::from_le_bytes([sub[1], sub[2]]);
                    gce_delay_ms = u32::from(delay_cs) * 10;
                    gce_trans = ((sub[0] & 0x01) != 0).then_some(sub[3]);
                }
            }
            0x2C => {
                if pos + 10 > bytes.len() {
                    break;
                }
                let left = u32::from(u16::from_le_bytes([bytes[pos + 1], bytes[pos + 2]]));
                let top = u32::from(u16::from_le_bytes([bytes[pos + 3], bytes[pos + 4]]));
                let iw = u32::from(u16::from_le_bytes([bytes[pos + 5], bytes[pos + 6]]));
                let ih = u32::from(u16::from_le_bytes([bytes[pos + 7], bytes[pos + 8]]));
                let ipacked = bytes[pos + 9];
                pos += 10;
                if iw == 0 || ih == 0 {
                    break;
                }
                let lct: Option<Vec<[u8; 3]>> = if (ipacked & 0x80) != 0 {
                    let count = 1usize << ((ipacked & 0x07) + 1);
                    let need = count * 3;
                    if pos + need > bytes.len() {
                        break;
                    }
                    let tbl = bytes[pos..pos + need]
                        .chunks_exact(3)
                        .map(|c| [c[0], c[1], c[2]])
                        .collect();
                    pos += need;
                    Some(tbl)
                } else {
                    None
                };
                if pos >= bytes.len() {
                    break;
                }
                let min_code = bytes[pos];
                pos += 1;
                let mut lzw_data = Vec::new();
                while pos < bytes.len() {
                    let blen = usize::from(bytes[pos]);
                    pos += 1;
                    if blen == 0 {
                        break;
                    }
                    if pos + blen > bytes.len() {
                        lzw_data.extend_from_slice(&bytes[pos..]);
                        pos = bytes.len();
                        break;
                    }
                    lzw_data.extend_from_slice(&bytes[pos..pos + blen]);
                    pos += blen;
                }
                let total_px = (iw as usize).saturating_mul(ih as usize);
                let indices = lzw_decompress_tolerant(min_code, &lzw_data, total_px);
                let pal = lct.as_deref().unwrap_or(&gct);
                for (p_idx, &ci) in indices.iter().enumerate() {
                    if gce_trans == Some(ci) {
                        continue;
                    }
                    let x = left + ((p_idx as u32) % iw);
                    let y = top + ((p_idx as u32) / iw);
                    if x < screen_w
                        && y < screen_h
                        && let Some(&[r, g, b]) = pal.get(usize::from(ci))
                    {
                        canvas.put_pixel(x, y, image::Rgba([r, g, b, 255]));
                    }
                }
                frames.push(DecodedAnimFrame {
                    image: canvas.clone(),
                    duration_ms: gce_delay_ms,
                });
                gce_delay_ms = 80;
                gce_trans = None;
            }
            _ => break,
        }
    }

    if frames.is_empty() {
        return Err(AvatarNormalizeError::DecodeFailed {
            detail: "GIF contains zero valid image frames".to_string(),
            i18n: "app.avatar.processFailed",
        });
    }
    if frames.len() == 1 {
        return Ok(DecodedSource::Static(frames.remove(0).image));
    }
    Ok(DecodedSource::Animated(frames))
}

pub(crate) fn decode_source(
    bytes: &[u8],
    format: SourceFormat,
) -> Result<DecodedSource, AvatarNormalizeError> {
    match format {
        SourceFormat::Gif => {
            if let Ok(decoder) = GifDecoder::new(Cursor::new(bytes))
                && let Ok(raw_frames) = decoder.into_frames().collect_frames()
                && !raw_frames.is_empty()
            {
                if raw_frames.len() == 1 {
                    let first = raw_frames.into_iter().next().expect("checked len == 1");
                    let buf = first.into_buffer();
                    check_dimensions(buf.width(), buf.height())?;
                    return Ok(DecodedSource::Static(buf));
                }
                let mut frames = Vec::with_capacity(raw_frames.len());
                for frame in raw_frames {
                    let duration_ms = delay_to_ms(frame.delay());
                    let image = frame.into_buffer();
                    check_dimensions(image.width(), image.height())?;
                    frames.push(DecodedAnimFrame { image, duration_ms });
                }
                return Ok(DecodedSource::Animated(frames));
            }
            decode_gif_tolerant(bytes)
        }
        SourceFormat::WebP if is_animated_webp(bytes) => {
            let decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(|e| {
                AvatarNormalizeError::DecodeFailed {
                    detail: e.to_string(),
                    i18n: "app.avatar.processFailed",
                }
            })?;
            let raw_frames = decoder.into_frames().collect_frames().map_err(|e| {
                AvatarNormalizeError::DecodeFailed {
                    detail: e.to_string(),
                    i18n: "app.avatar.processFailed",
                }
            })?;
            if raw_frames.is_empty() {
                return Err(AvatarNormalizeError::DecodeFailed {
                    detail: "animated WebP contains zero frames".to_string(),
                    i18n: "app.avatar.processFailed",
                });
            }
            if raw_frames.len() == 1 {
                let first = raw_frames.into_iter().next().expect("checked len == 1");
                let buf = first.into_buffer();
                check_dimensions(buf.width(), buf.height())?;
                return Ok(DecodedSource::Static(buf));
            }
            let mut frames = Vec::with_capacity(raw_frames.len());
            for frame in raw_frames {
                let duration_ms = delay_to_ms(frame.delay());
                let image = frame.into_buffer();
                check_dimensions(image.width(), image.height())?;
                frames.push(DecodedAnimFrame { image, duration_ms });
            }
            Ok(DecodedSource::Animated(frames))
        }
        SourceFormat::Png | SourceFormat::Jpeg | SourceFormat::WebP => {
            let img_fmt = match format {
                SourceFormat::Png => ImageFormat::Png,
                SourceFormat::Jpeg => ImageFormat::Jpeg,
                SourceFormat::WebP => ImageFormat::WebP,
                SourceFormat::Gif => ImageFormat::Gif,
            };
            let decoded = image::load_from_memory_with_format(bytes, img_fmt).map_err(|e| {
                AvatarNormalizeError::DecodeFailed {
                    detail: e.to_string(),
                    i18n: "app.avatar.processFailed",
                }
            })?;
            check_dimensions(decoded.width(), decoded.height())?;
            Ok(DecodedSource::Static(decoded.into_rgba8()))
        }
    }
}
