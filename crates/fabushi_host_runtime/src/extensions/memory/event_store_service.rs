//! Memory Host Event Store, Types & Bounded Sanitization
//!
//! Mirrors upstream OpenClaw `src/memory-host-sdk/event-store.ts` & `event-types.ts`:
//! Stores memory recall and promotion events with strict payload limits (10 items, 256B path, 2KB text)
//! and bounds diagnostic truncation while keeping aggregate counts exact.

use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};


pub const MAX_MEMORY_HOST_EVENT_ITEMS: usize = 10;
pub const MAX_MEMORY_HOST_EVENT_TEXT_BYTES: usize = 2 * 1024;
pub const MAX_MEMORY_HOST_EVENT_PATH_BYTES: usize = 256;


#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRecallResult {
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryHostPromotionCandidateItem {
    pub key: String,
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub score: f64,
    pub recall_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MemoryHostEventRecord {
    #[serde(rename = "memory.recall.recorded")]
    RecallRecorded {
        timestamp: String,
        query: String,
        result_count: usize,
        results: Vec<MemoryRecallResult>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        storage_truncated: bool,
    },
    #[serde(rename = "memory.recall.skipped")]
    RecallSkipped {
        timestamp: String,
        query: String,
        reason: String,
        eligible_result_count: usize,
        skipped_result_count: usize,
        results: Vec<MemoryRecallResult>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        storage_truncated: bool,
    },
    #[serde(rename = "memory.promotion.applied")]
    PromotionApplied {
        timestamp: String,
        memory_path: String,
        applied: usize,
        candidates: Vec<MemoryHostPromotionCandidateItem>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        storage_truncated: bool,
    },
    #[serde(rename = "memory.dream.completed")]
    DreamCompleted {
        timestamp: String,
        phase: String,
        outcome: String, // "completed" | "failed"
        duration_ms: u64,
        candidates_seen: usize,
        promoted_count: usize,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        storage_truncated: bool,
    },
}

impl MemoryHostEventRecord {
    pub fn is_truncated(&self) -> bool {
        match self {
            Self::RecallRecorded { storage_truncated, .. } => *storage_truncated,
            Self::RecallSkipped { storage_truncated, .. } => *storage_truncated,
            Self::PromotionApplied { storage_truncated, .. } => *storage_truncated,
            Self::DreamCompleted { storage_truncated, .. } => *storage_truncated,
        }
    }
}

/// Clamps string to max bytes without splitting UTF-8 characters.
fn truncate_str_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut boundary = max_bytes;
    while boundary > 0 && !s.is_char_boundary(boundary) {
        boundary -= 1;
    }
    &s[..boundary]
}


