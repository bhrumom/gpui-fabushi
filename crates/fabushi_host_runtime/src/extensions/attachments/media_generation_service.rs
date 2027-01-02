use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::extensions::attachments::media_understanding_service::{
    MAX_TIMER_TIMEOUT_MS, MIN_MEDIA_TIMEOUT_MS,
};

pub const DEFAULT_MAX_INPUT_IMAGES: usize = 10;
pub const DEFAULT_VIDEO_MAX_BYTES: usize = 100 * 1024 * 1024; // 100MB

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MusicGenerationOutputFormat {
    Mp3,
    Wav,
}

impl MusicGenerationOutputFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Wav => "wav",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "mp3" => Some(Self::Mp3),
            "wav" => Some(Self::Wav),
            _ => None,
        }
    }

    pub fn mime_type(&self) -> &'static str {
        match self {
            Self::Mp3 => "audio/mpeg",
            Self::Wav => "audio/wav",
        }
    }
}


#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedVideoAsset {
    pub buffer: Option<Vec<u8>>,
    pub url: Option<String>,
    pub mime_type: String,
    pub file_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MusicGenerationModeCapabilities {
    pub max_tracks: Option<usize>,
    pub max_duration_seconds: Option<u32>,
    pub supports_lyrics: bool,
    pub supports_instrumental: bool,
    pub supports_duration: bool,
    pub supports_format: bool,
    pub supported_formats: Vec<MusicGenerationOutputFormat>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MusicGenerationEditCapabilities {
    pub enabled: bool,
    pub max_input_images: Option<usize>,
    pub mode_capabilities: MusicGenerationModeCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MusicGenerationProviderCapabilities {
    pub base: MusicGenerationModeCapabilities,
    pub edit: Option<MusicGenerationEditCapabilities>,
}





pub fn greatest_common_divisor(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    if a == 0 { 1 } else { a }
}

pub fn derive_aspect_ratio_from_size(size: &str) -> Option<String> {
    let (w, h) = parse_size_dimensions(size)?;
    let gcd = greatest_common_divisor(w as u64, h as u64);
    Some(format!("{}:{}", (w as u64) / gcd, (h as u64) / gcd))
}

pub fn parse_aspect_ratio_value(raw: &str) -> Option<(f64, f64, f64)> {
    let trimmed = raw.trim();
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() != 2 {
        return None;
    }
    let w: f64 = parts[0].trim().parse().ok()?;
    let h: f64 = parts[1].trim().parse().ok()?;
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    Some((w, h, w / h))
}

pub fn parse_size_dimensions(raw: &str) -> Option<(u32, u32)> {
    let trimmed = raw.trim();
    let parts: Vec<&str> = trimmed.split(|c| c == 'x' || c == 'X').collect();
    if parts.len() != 2 {
        return None;
    }
    let w: u32 = parts[0].trim().parse().ok()?;
    let h: u32 = parts[1].trim().parse().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}



pub fn parse_resolution_rank(resolution: &str) -> Option<(f64, &'static str)> {
    let trimmed = resolution.trim();
    if trimmed.is_empty() {
        return None;
    }
    let last = trimmed.chars().last()?.to_ascii_uppercase();
    let num_part = &trimmed[..trimmed.len() - 1];
    let val: f64 = num_part.trim().parse().ok()?;
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    if last == 'K' {
        Some((val * 1000.0, "K"))
    } else if last == 'P' {
        Some((val, "P"))
    } else {
        None
    }
}



