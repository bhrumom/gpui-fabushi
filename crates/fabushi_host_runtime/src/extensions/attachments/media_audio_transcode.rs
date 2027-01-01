use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use regex::Regex;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::extensions::attachments::media_facts::{is_image_media_fact, MediaFact};

pub const MEDIA_FFMPEG_MAX_BUFFER_BYTES: usize = 10 * 1024 * 1024;
pub const MEDIA_FFPROBE_TIMEOUT_MS: u64 = 10_000;
pub const MEDIA_FFMPEG_TIMEOUT_MS: u64 = 45_000;

pub const DEFAULT_TEMP_PREFIX: &str = "audio-opus-";
pub const DEFAULT_OUTPUT_FILE_NAME: &str = "voice.opus";

static VOICE_MESSAGE_EXTENSIONS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    let mut s = HashSet::new();
    s.insert(".oga");
    s.insert(".ogg");
    s.insert(".opus");
    s.insert(".mp3");
    s.insert(".m4a");
    s
});

static VOICE_MESSAGE_MIMES: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    let mut s = HashSet::new();
    s.insert("audio/ogg");
    s.insert("audio/opus");
    s.insert("audio/mpeg");
    s.insert("audio/mp3");
    s.insert("audio/mp4");
    s.insert("audio/x-m4a");
    s.insert("audio/m4a");
    s
});

static PATH_PARENT_SEGMENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[\\/])\.\.(?:[\\/]|$)").expect("valid regex"));
static FORWARD_NETWORK_PATH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^//").expect("valid regex"));
static FILE_URL_PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^file:(?://)?").expect("valid regex"));


/// Checks whether MIME type or filename is compatible with voice-message delivery.
pub fn is_voice_message_compatible_audio(content_type: Option<&str>, file_name: Option<&str>) -> bool {
    if let Some(ct) = content_type {
        let norm = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if VOICE_MESSAGE_MIMES.contains(norm.as_str()) {
            return true;
        }
    }

    if let Some(name) = file_name {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            let lower = trimmed.to_ascii_lowercase();
            for ext in VOICE_MESSAGE_EXTENSIONS.iter() {
                if lower.ends_with(ext) {
                    return true;
                }
            }
        }
    }

    false
}


fn normalize_absolute_local_path(val: &str) -> String {
    let p = Path::new(val);
    if !p.is_absolute()
        || PATH_PARENT_SEGMENT_RE.is_match(val)
        || FORWARD_NETWORK_PATH_RE.is_match(val)
    {
        return val.to_string();
    }
    // Clean path separators without resolving symlinks
    let mut components = Vec::new();
    for c in p.components() {
        match c {
            std::path::Component::Normal(s) => components.push(s.to_string_lossy().into_owned()),
            std::path::Component::RootDir => components.push("".to_string()),
            std::path::Component::Prefix(prefix) => components.push(prefix.as_os_str().to_string_lossy().into_owned()),
            _ => return val.to_string(),
        }
    }
    if val.starts_with('/') {
        format!("/{}", components.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("/"))
    } else {
        components.join("/")
    }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PromptImageOrderEntry {
    Inline,
    Offloaded,
}





#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpusTranscodeArgs {
    pub input_path: PathBuf,
    pub output_path: PathBuf,
    pub bitrate: String,
    pub sample_rate_hz: u32,
    pub channels: u32,
    pub max_duration_seconds: Option<u64>,
}

