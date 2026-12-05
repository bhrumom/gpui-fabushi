//! Pure-Rust avatar WebP square normalizer and RIFF animated WebP muxer.

use std::path::Path;

use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::{ExtendedColorType, RgbaImage};
use openbot_contracts::limits::AVATAR_IMAGE_LIMITS;

use super::image_normalizer_decode::*;

fn crop_and_resize_square(source: &RgbaImage, output_size: u32) -> RgbaImage {
    let crop = avatar_crop(source.width(), source.height());
    let cropped = if crop.source_x == 0
        && crop.source_y == 0
        && crop.source_size == source.width()
        && crop.source_size == source.height()
    {
        source.clone()
    } else {
        image::imageops::crop_imm(
            source,
            crop.source_x,
            crop.source_y,
            crop.source_size,
            crop.source_size,
        )
        .to_image()
    };
    if cropped.width() == output_size && cropped.height() == output_size {
        cropped
    } else {
        image::imageops::resize(&cropped, output_size, output_size, FilterType::Lanczos3)
    }
}

fn quantize_rgba_for_quality(rgba: &RgbaImage, quality: f64) -> Vec<u8> {
    let raw = rgba.as_raw();
    let step_f = ((1.0 - quality.clamp(0.1, 1.0)) * 96.0).round();
    let q = (step_f as u16).clamp(2, 64);
    let half = q / 2;
    let mut out = Vec::with_capacity(raw.len());
    for px in raw.chunks_exact(4) {
        let r = (((u16::from(px[0]) + half) / q) * q).min(255) as u8;
        let g = (((u16::from(px[1]) + half) / q) * q).min(255) as u8;
        let b = (((u16::from(px[2]) + half) / q) * q).min(255) as u8;
        let a = if px[3] == 0 || px[3] == 255 {
            px[3]
        } else {
            (((u16::from(px[3]) + half) / q) * q).min(255) as u8
        };
        out.extend_from_slice(&[r, g, b, a]);
    }
    out
}

fn encode_still_webp_buf(raw_rgba: &[u8], size: u32) -> Result<Vec<u8>, AvatarNormalizeError> {
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .encode(raw_rgba, size, size, ExtendedColorType::Rgba8)
        .map_err(|e| AvatarNormalizeError::EncodeFailed {
            detail: e.to_string(),
            i18n: "app.avatar.processFailed",
        })?;
    Ok(out)
}

fn encode_still_frame(
    square: &RgbaImage,
    size: u32,
    quality: f64,
    try_lossless_first: bool,
) -> Result<Vec<u8>, AvatarNormalizeError> {
    if try_lossless_first {
        let lossless = encode_still_webp_buf(square.as_raw(), size)?;
        if lossless.len() <= AVATAR_IMAGE_LIMITS.stored_bytes {
            return Ok(lossless);
        }
    }
    let quantized = quantize_rgba_for_quality(square, quality);
    encode_still_webp_buf(&quantized, size)
}

fn le24(value: u32) -> [u8; 3] {
    [
        (value & 0xFF) as u8,
        ((value >> 8) & 0xFF) as u8,
        ((value >> 16) & 0xFF) as u8,
    ]
}

fn append_riff_chunk(target: &mut Vec<u8>, four_cc: &[u8; 4], payload: &[u8]) {
    target.extend_from_slice(four_cc);
    target.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    target.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        target.push(0);
    }
}

/// Extracts `ALPH`, `VP8 `, and `VP8L` bitstream subchunks (including even-byte RIFF padding)
/// from an encoded single-frame `RIFF....WEBP` buffer (`avatar-image.ts:frameData`, `L89-L101`).
pub fn extract_webp_frame_subchunks(still_webp: &[u8]) -> Result<Vec<u8>, AvatarNormalizeError> {
    if still_webp.len() < 12 || &still_webp[0..4] != b"RIFF" || &still_webp[8..12] != b"WEBP" {
        return Err(AvatarNormalizeError::EncodeFailed {
            detail: "invalid RIFF WEBP header in encoded frame".to_string(),
            i18n: "app.avatar.processFailed",
        });
    }
    let mut out = Vec::new();
    let mut offset = 12usize;
    while offset + 8 <= still_webp.len() {
        let four_cc = &still_webp[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            still_webp[offset + 4],
            still_webp[offset + 5],
            still_webp[offset + 6],
            still_webp[offset + 7],
        ]) as usize;
        let padded = chunk_size + (chunk_size % 2);
        let end_unpadded = offset.saturating_add(8).saturating_add(chunk_size);
        if end_unpadded > still_webp.len() {
            return Err(AvatarNormalizeError::EncodeFailed {
                detail: "truncated subchunk in encoded WebP frame".to_string(),
                i18n: "app.avatar.processFailed",
            });
        }
        let next = offset.saturating_add(8).saturating_add(padded);
        if four_cc == b"ALPH" || four_cc == b"VP8 " || four_cc == b"VP8L" {
            if next <= still_webp.len() {
                out.extend_from_slice(&still_webp[offset..next]);
            } else {
                out.extend_from_slice(&still_webp[offset..end_unpadded]);
                if chunk_size % 2 == 1 {
                    out.push(0);
                }
            }
        }
        offset = next;
    }
    if out.is_empty() {
        return Err(AvatarNormalizeError::EncodeFailed {
            detail: "missing VP8/VP8L bitstream chunk in encoded WebP frame".to_string(),
            i18n: "app.avatar.processFailed",
        });
    }
    Ok(out)
}

/// Muxes extracted frame bitstreams into an extended `RIFF....WEBP` (`VP8X 0x12 + ANIM + ANMF 0x02`)
/// container matching `avatar-image.ts:animatedWebp` (`L103-L122`).
pub fn mux_animated_webp(frames: &[(Vec<u8>, u32)], size: u32) -> Vec<u8> {
    let minus_one = size.saturating_sub(1);
    let w24 = le24(minus_one);
    let h24 = le24(minus_one);
    let extent = [w24[0], w24[1], w24[2], h24[0], h24[1], h24[2]];

    let mut body = Vec::new();
    let vp8x_payload = [
        0x12, 0x00, 0x00, 0x00, extent[0], extent[1], extent[2], extent[3], extent[4], extent[5],
    ];
    append_riff_chunk(&mut body, b"VP8X", &vp8x_payload);
    append_riff_chunk(&mut body, b"ANIM", &[0u8; 6]);

    for (subchunks, duration_ms) in frames {
        let dur = le24((*duration_ms).min(0xFF_FFFF));
        let mut anmf_payload = Vec::with_capacity(16 + subchunks.len());
        anmf_payload.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        anmf_payload.extend_from_slice(&extent);
        anmf_payload.extend_from_slice(&dur);
        anmf_payload.push(0x02);
        anmf_payload.extend_from_slice(subchunks);
        append_riff_chunk(&mut body, b"ANMF", &anmf_payload);
    }

    let riff_size = (body.len() + 4) as u32;
    let mut out = Vec::with_capacity(12 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&body);
    out
}

fn build_output(
    bytes: Vec<u8>,
    size: u32,
    animated: bool,
    frame_count: usize,
) -> NormalizedAvatarOutput {
    let magic = if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "RIFF....WEBP".to_string()
    } else {
        String::new()
    };
    let byte_length = bytes.len();
    NormalizedAvatarOutput {
        mime: "image/webp".to_string(),
        width: size,
        height: size,
        byte_length,
        magic,
        animated,
        frame_count,
        bytes,
    }
}

fn mime_hint_for_path(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "svg" => Some("image/svg+xml"),
        "bmp" => Some("image/bmp"),
        "tif" | "tiff" => Some("image/tiff"),
        "ico" => Some("image/x-icon"),
        "avif" => Some("image/avif"),
        "txt" | "md" => Some("text/plain"),
        "json" => Some("application/json"),
        "pdf" => Some("application/pdf"),
        _ => None,
    }
}

pub struct AvatarImageNormalizer;

impl AvatarImageNormalizer {
    pub fn normalize_bytes(
        bytes: &[u8],
        mime_hint: Option<&str>,
    ) -> Result<NormalizedAvatarOutput, AvatarNormalizeError> {
        let format = validate_source_format(bytes, mime_hint)?;
        let decoded = decode_source(bytes, format)?;

        for (index, output_size) in OUTPUT_SIZES.iter().copied().enumerate() {
            let quality = OUTPUT_QUALITIES.get(index).copied().unwrap_or(0.70);
            match &decoded {
                DecodedSource::Static(rgba) => {
                    let square = crop_and_resize_square(rgba, output_size);
                    let encoded = encode_still_frame(&square, output_size, quality, index == 0)?;
                    if encoded.len() <= AVATAR_IMAGE_LIMITS.stored_bytes {
                        return Ok(build_output(encoded, output_size, false, 1));
                    }
                }
                DecodedSource::Animated(frames) => {
                    let frame_count = frames.len();
                    let per_frame_lossless_cap =
                        AVATAR_IMAGE_LIMITS.stored_bytes / frame_count.max(1);
                    let mut mux_frames = Vec::with_capacity(frame_count);
                    let mut cumulative_bytes = 0usize;
                    let mut exceeded = false;

                    for frame in frames {
                        let square = crop_and_resize_square(&frame.image, output_size);
                        let still = if index == 0 {
                            let lossless = encode_still_webp_buf(square.as_raw(), output_size)?;
                            if lossless.len() <= per_frame_lossless_cap {
                                lossless
                            } else {
                                encode_still_frame(&square, output_size, quality, false)?
                            }
                        } else {
                            encode_still_frame(&square, output_size, quality, false)?
                        };
                        let subchunks = extract_webp_frame_subchunks(&still)?;
                        cumulative_bytes = cumulative_bytes.saturating_add(subchunks.len());
                        if cumulative_bytes > AVATAR_IMAGE_LIMITS.stored_bytes {
                            exceeded = true;
                            break;
                        }
                        mux_frames.push((subchunks, frame.duration_ms));
                    }

                    if !exceeded {
                        let muxed = mux_animated_webp(&mux_frames, output_size);
                        if muxed.len() <= AVATAR_IMAGE_LIMITS.stored_bytes {
                            return Ok(build_output(muxed, output_size, true, frame_count));
                        }
                    }
                }
            }
        }

        Err(AvatarNormalizeError::OutputTooLarge {
            limit: AVATAR_IMAGE_LIMITS.stored_bytes,
            i18n: "app.avatar.tooLarge",
        })
    }

    pub fn normalize_file(
        input: &Path,
        output: Option<&Path>,
    ) -> Result<NormalizedAvatarOutput, AvatarNormalizeError> {
        let hint = mime_hint_for_path(input);
        if let Some(raw_hint) = hint
            && !ACCEPTED_SOURCE_MIMES.contains(&raw_hint)
        {
            return Err(AvatarNormalizeError::UnsupportedType {
                mime_hint: Some(raw_hint.to_string()),
                i18n: "app.avatar.type",
            });
        }

        let meta = std::fs::metadata(input).map_err(|e| AvatarNormalizeError::Io {
            detail: e.to_string(),
            i18n: "app.avatar.processFailed",
        })?;
        if meta.len() > AVATAR_IMAGE_LIMITS.source_bytes as u64 {
            return Err(AvatarNormalizeError::SourceTooLarge {
                byte_length: usize::try_from(meta.len()).unwrap_or(usize::MAX),
                limit: AVATAR_IMAGE_LIMITS.source_bytes,
                i18n: "app.avatar.size",
            });
        }

        let bytes = std::fs::read(input).map_err(|e| AvatarNormalizeError::Io {
            detail: e.to_string(),
            i18n: "app.avatar.processFailed",
        })?;
        let normalized = Self::normalize_bytes(&bytes, hint)?;

        if let Some(out_path) = output {
            if let Some(parent) = out_path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent).map_err(|e| AvatarNormalizeError::Io {
                    detail: e.to_string(),
                    i18n: "app.avatar.processFailed",
                })?;
            }
            std::fs::write(out_path, &normalized.bytes).map_err(|e| AvatarNormalizeError::Io {
                detail: e.to_string(),
                i18n: "app.avatar.processFailed",
            })?;
        }

        Ok(normalized)
    }
}

