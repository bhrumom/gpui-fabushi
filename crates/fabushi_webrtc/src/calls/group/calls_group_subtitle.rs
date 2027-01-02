//! Group Call Subtitle & Captions: `CallsGroupSubtitle`
//! Formats and lays out real-time speech captions in group calls.

use serde::{Deserialize, Serialize};

/// Caption segment from speech recognition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleSegment {
    pub speaker_id: u64,
    pub speaker_name: String,
    pub text: String,
    pub timestamp_ms: i64,
    pub duration_ms: u64,
}

/// Parity component for `CallsGroupSubtitle`.
#[derive(Debug, Clone, Default)]
pub struct CallsGroupSubtitle {
    pub active_captions: Vec<SubtitleSegment>,
    pub max_captions: usize,
    pub is_enabled: bool,
}

impl CallsGroupSubtitle {
    pub fn new() -> Self {
        Self {
            active_captions: Vec::new(),
            max_captions: 3,
            is_enabled: true,
        }
    }


    pub fn purge_expired(&mut self, now_ms: i64) {
        self.active_captions.retain(|c| now_ms - c.timestamp_ms < c.duration_ms as i64);
    }

}
