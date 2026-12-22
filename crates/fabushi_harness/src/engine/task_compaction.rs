//! Safe cut-point executor context compaction (`ContextCompactor`), archive lineage
//! `recall_context`, and old-screenshot pruning fallback.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use super::task_whiteboard::{
    COMPACTION_IMAGE_PLACEHOLDER, COMPACTION_REQUIRED_SECTIONS, COMPACTION_TOKENS_PER_MEDIA,
    DEFAULT_COMPACTION_OUTPUT_RESERVE, MAX_COMPACTION_IMAGE_BYTES,
    MAX_COMPACTION_SUMMARY_FAILURES, WHITEBOARD_PAGE_CHARS, WhiteboardError,
};
use crate::atomic_io::{truncate_utf8_bytes, write_file_atomic};

/// Role of a message inside an executor transcript subject to safe cut-point compaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionMessageRole {
    System,
    User,
    Assistant,
    ToolResult,
}

/// Structured message entry evaluated by [`ContextCompactor`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionMessage {
    pub role: CompactionMessageRole,
    pub text: String,
    /// Tool calls opened by an assistant message (must all be resolved before a valid cut point).
    #[serde(default)]
    pub tool_call_ids: Vec<String>,
    /// Tool calls resolved by a tool-result message.
    #[serde(default)]
    pub tool_result_ids: Vec<String>,
    /// Deferred tools revealed in this message (preserved across compaction boundaries).
    #[serde(default)]
    pub tools_revealed: Vec<String>,
    /// Number of inline binary image attachments carried by this message.
    #[serde(default)]
    pub image_count: usize,
    /// Cumulative raw bytes of inline image attachments carried by this message.
    #[serde(default)]
    pub image_bytes: usize,
    /// Optional provider-reported total tokens (`input + output`) for response anchoring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_total_tokens: Option<usize>,
}

/// Compaction thresholds derived from model window and explicit token limits.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CompactionPolicy {
    pub context_window: Option<usize>,
    pub max_output_tokens: Option<usize>,
    pub token_threshold: Option<usize>,
    pub fraction: Option<f64>,
    pub max_image_bytes: usize,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            context_window: None,
            max_output_tokens: None,
            token_threshold: None,
            fraction: None,
            max_image_bytes: MAX_COMPACTION_IMAGE_BYTES,
        }
    }
}

impl CompactionPolicy {
    /// Computes the effective token threshold (`min(token_threshold, (window - reserve) * fraction)`).
    pub fn effective_token_threshold(&self) -> Option<usize> {
        let window_cap = self.fraction.and_then(|frac| {
            let cw = self.context_window?;
            let reserve = self
                .max_output_tokens
                .unwrap_or(DEFAULT_COMPACTION_OUTPUT_RESERVE);
            let usable = cw.saturating_sub(reserve);
            Some(((usable as f64) * frac.clamp(0.05, 0.95)).floor().max(1.0) as usize)
        });
        match (self.token_threshold, window_cap) {
            (Some(t), Some(w)) => Some(t.min(w)),
            (Some(t), None) => Some(t),
            (None, Some(w)) => Some(w),
            (None, None) => None,
        }
    }
}

/// Estimates token count for a transcript (`utf8_bytes / 3 + media * 4096`), anchoring to the
/// latest `reported_total_tokens` when `use_usage` is enabled and no newer handoff/user prompt
/// invalidated it.
pub fn estimate_transcript_tokens(messages: &[CompactionMessage], use_usage: bool) -> usize {
    let part_estimate = |m: &CompactionMessage| -> usize {
        let json_bytes = m.text.len()
            + m.tool_call_ids.iter().map(String::len).sum::<usize>()
            + m.tool_result_ids.iter().map(String::len).sum::<usize>()
            + 32;
        let text_tokens = json_bytes.div_ceil(3);
        text_tokens.saturating_add(m.image_count.saturating_mul(COMPACTION_TOKENS_PER_MEDIA))
    };
    if use_usage {
        if let Some((idx, base)) = messages
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, m)| m.reported_total_tokens.map(|tok| (i, tok)))
        {
            let tail: usize = messages[idx + 1..].iter().map(part_estimate).sum();
            return base.saturating_add(tail);
        }
    }
    messages.iter().map(part_estimate).sum()
}

/// Returns total inline image bytes across `messages`.
pub fn total_transcript_image_bytes(messages: &[CompactionMessage]) -> usize {
    messages
        .iter()
        .fold(0usize, |acc, m| acc.saturating_add(m.image_bytes))
}

/// Finds the earliest safe cut-point index `cut` (`1 < cut <= len - 2`) where ZERO tool calls are
/// open/pending, `messages[cut]` starts a new assistant turn, and keeping `[first, ..messages[cut..]]`
/// satisfies both token (`< target_tokens * 0.8`) and image (`< max_image_bytes * 0.5`) budgets.
pub fn find_safe_compaction_cut(
    messages: &[CompactionMessage],
    token_threshold: Option<usize>,
    max_image_bytes: usize,
) -> Option<usize> {
    if messages.len() < 4 {
        return None;
    }
    let target_tail_tokens = token_threshold.map(|t| ((t as f64) * 0.65 * 0.80) as usize);
    let target_tail_media = max_image_bytes / 2;

    let mut pending_calls: HashSet<&str> = HashSet::new();
    let mut candidate_cuts: Vec<usize> = Vec::new();
    for (idx, msg) in messages.iter().enumerate() {
        for cid in &msg.tool_call_ids {
            pending_calls.insert(cid.as_str());
        }
        for rid in &msg.tool_result_ids {
            pending_calls.remove(rid.as_str());
        }
        let cut = idx + 1;
        if pending_calls.is_empty()
            && cut > 1
            && cut <= messages.len().saturating_sub(2)
            && messages[cut].role == CompactionMessageRole::Assistant
        {
            candidate_cuts.push(cut);
        }
    }

    for cut in candidate_cuts {
        let mut preview = Vec::with_capacity(1 + messages.len() - cut);
        preview.push(messages[0].clone());
        preview.extend_from_slice(&messages[cut..]);
        let tail_tokens = estimate_transcript_tokens(&preview, false);
        let tail_media = total_transcript_image_bytes(&preview);
        let tokens_ok = target_tail_tokens.map_or(true, |lim| tail_tokens < lim);
        let media_ok = tail_media < target_tail_media;
        if tokens_ok && media_ok {
            return Some(cut);
        }
    }
    None
}

/// Prunes inline screenshots from all messages strictly preceding the last `Assistant` message,
/// keeping conversation and tool-call structure intact while freeing image payload bytes.
pub fn prune_old_images(messages: &[CompactionMessage]) -> (Vec<CompactionMessage>, usize) {
    let keep_from = messages
        .iter()
        .rposition(|m| m.role == CompactionMessageRole::Assistant)
        .unwrap_or(0);
    let mut pruned_images = 0usize;
    let out: Vec<CompactionMessage> = messages
        .iter()
        .enumerate()
        .map(|(idx, m)| {
            if idx < keep_from && m.image_count > 0 {
                pruned_images = pruned_images.saturating_add(m.image_count);
                let mut cloned = m.clone();
                cloned.image_count = 0;
                cloned.image_bytes = 0;
                if !cloned.text.is_empty() {
                    cloned.text.push('\n');
                }
                cloned.text.push_str(COMPACTION_IMAGE_PLACEHOLDER);
                cloned
            } else {
                m.clone()
            }
        })
        .collect();
    (out, pruned_images)
}

/// Validates that a compaction summary contains all 5 mandatory structured headings.
pub fn validate_compaction_summary(summary: &str) -> bool {
    let upper = summary.to_ascii_uppercase();
    COMPACTION_REQUIRED_SECTIONS
        .iter()
        .all(|section| upper.contains(section))
}

/// Outcome of attempting safe cut-point context compaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum CompactionOutcome {
    NotNeeded,
    Compacted {
        archive_id: String,
        cut_index: usize,
        tokens_before: usize,
        tokens_after: usize,
        revealed_tools_preserved: Vec<String>,
        messages: Vec<CompactionMessage>,
    },
    ImagesPrunedFallback {
        pruned_images: usize,
        bytes_before: usize,
        bytes_after: usize,
        messages: Vec<CompactionMessage>,
    },
    Skipped {
        reason: String,
    },
}

/// Stateful per-step context compactor tracking archive lineage and consecutive summary failures.
#[derive(Debug, Clone)]
pub struct ContextCompactor {
    policy: CompactionPolicy,
    archive_dir: PathBuf,
    archive_lineage: Vec<String>,
    summary_failures: u32,
}

impl ContextCompactor {
    pub fn new(policy: CompactionPolicy, archive_dir: impl Into<PathBuf>) -> Self {
        Self {
            policy,
            archive_dir: archive_dir.into(),
            archive_lineage: Vec::new(),
            summary_failures: 0,
        }
    }

    pub fn archive_lineage(&self) -> &[String] {
        &self.archive_lineage
    }

    pub fn summary_disabled(&self) -> bool {
        self.summary_failures >= MAX_COMPACTION_SUMMARY_FAILURES
    }

    /// Evaluates triggers and compacts `messages` using caller-supplied `summarize` closure.
    pub fn compact_if_needed<F>(
        &mut self,
        messages: &[CompactionMessage],
        summarize: F,
    ) -> Result<CompactionOutcome, WhiteboardError>
    where
        F: FnOnce(&[CompactionMessage]) -> Result<String, String>,
    {
        let tokens_before = estimate_transcript_tokens(messages, true);
        let bytes_before = total_transcript_image_bytes(messages);
        let token_threshold = self.policy.effective_token_threshold();
        let token_triggered = token_threshold.is_some_and(|t| tokens_before > t);
        let media_triggered = bytes_before > self.policy.max_image_bytes;

        if !token_triggered && !media_triggered {
            return Ok(CompactionOutcome::NotNeeded);
        }

        if self.summary_disabled() {
            return Ok(self.try_image_prune_fallback(messages, bytes_before, "summary_disabled"));
        }

        let Some(cut) = find_safe_compaction_cut(
            messages,
            token_threshold,
            self.policy.max_image_bytes,
        ) else {
            return Ok(self.try_image_prune_fallback(messages, bytes_before, "no_safe_cut_point"));
        };

        let archive_id = format!("context-{}.json", Uuid::new_v4().simple());
        let archive_path = self.archive_dir.join(&archive_id);
        let raw_archive = serde_json::to_vec_pretty(messages).map_err(|e| WhiteboardError::Io {
            reason: e.to_string(),
        })?;
        write_file_atomic(&archive_path, &raw_archive, true).map_err(|e| WhiteboardError::Io {
            reason: e.to_string(),
        })?;

        let summary_text = match summarize(&messages[..cut]) {
            Ok(s) if validate_compaction_summary(&s) => s,
            _ => {
                let _ = fs::remove_file(&archive_path);
                self.summary_failures = self.summary_failures.saturating_add(1);
                return Ok(self.try_image_prune_fallback(
                    messages,
                    bytes_before,
                    "invalid_or_failed_summary",
                ));
            }
        };

        let mut revealed_set = BTreeSet::new();
        for msg in &messages[..cut] {
            for tool in &msg.tools_revealed {
                if !tool.trim().is_empty() {
                    revealed_set.insert(tool.clone());
                }
            }
        }
        let revealed_tools: Vec<String> = revealed_set.into_iter().collect();

        let mut manifest = self.archive_lineage.clone();
        manifest.push(archive_id.clone());
        let handoff_body = format!(
            "Original trace: {} ({} messages)\nArchive manifest, oldest first: {}\n\n{}",
            archive_id,
            messages.len(),
            serde_json::to_string(&manifest).unwrap_or_else(|_| "[]".to_string()),
            summary_text.trim()
        );
        let handoff_msg = CompactionMessage {
            role: CompactionMessageRole::User,
            text: handoff_body,
            tool_call_ids: Vec::new(),
            tool_result_ids: Vec::new(),
            tools_revealed: revealed_tools.clone(),
            image_count: 0,
            image_bytes: 0,
            reported_total_tokens: None,
        };

        let mut compacted = Vec::with_capacity(2 + messages.len() - cut);
        compacted.push(messages[0].clone());
        compacted.push(handoff_msg);
        compacted.extend_from_slice(&messages[cut..]);

        let tokens_after = estimate_transcript_tokens(&compacted, false);
        let bytes_after = total_transcript_image_bytes(&compacted);
        let target_ok = token_threshold.map_or(true, |t| tokens_after < ((t as f64) * 0.65) as usize);
        let media_ok = bytes_after < (self.policy.max_image_bytes / 2);

        if tokens_after >= tokens_before || !target_ok || !media_ok {
            let _ = fs::remove_file(&archive_path);
            self.summary_failures = self.summary_failures.saturating_add(1);
            return Ok(self.try_image_prune_fallback(
                messages,
                bytes_before,
                "compaction_did_not_shrink_enough",
            ));
        }

        self.summary_failures = 0;
        self.archive_lineage.push(archive_id.clone());
        Ok(CompactionOutcome::Compacted {
            archive_id,
            cut_index: cut,
            tokens_before,
            tokens_after,
            revealed_tools_preserved: revealed_tools,
            messages: compacted,
        })
    }

    fn try_image_prune_fallback(
        &self,
        messages: &[CompactionMessage],
        bytes_before: usize,
        skip_reason: &str,
    ) -> CompactionOutcome {
        let (pruned, count) = prune_old_images(messages);
        let bytes_after = total_transcript_image_bytes(&pruned);
        if count > 0 && bytes_after < bytes_before && bytes_after <= self.policy.max_image_bytes {
            CompactionOutcome::ImagesPrunedFallback {
                pruned_images: count,
                bytes_before,
                bytes_after,
                messages: pruned,
            }
        } else {
            CompactionOutcome::Skipped {
                reason: skip_reason.to_string(),
            }
        }
    }
}

/// Validates canonical archive filename `context-<32 lowercase hex>.json`.
pub fn is_valid_archive_id(archive_id: &str) -> bool {
    let Some(rest) = archive_id.strip_prefix("context-") else {
        return false;
    };
    let Some(hex_part) = rest.strip_suffix(".json") else {
        return false;
    };
    hex_part.len() == 32
        && hex_part
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Paginated historical archive view returned by `recall_context`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecallContextPage {
    pub archive_id: String,
    pub message_index: usize,
    pub content: String,
    pub next_offset: Option<usize>,
    pub next_message_index: Option<usize>,
    pub historical: bool,
}

/// Safely reads a historical compaction archive (`context-<32hex>.json`) in 6,000-char pages,
/// rejecting traversal/symlinks and stripping binary media details.
pub fn recall_context_archive(
    archive_dir: &Path,
    archive_id: &str,
    message_index: usize,
    offset: usize,
) -> Result<RecallContextPage, WhiteboardError> {
    if !is_valid_archive_id(archive_id) {
        return Err(WhiteboardError::InvalidArchiveId {
            archive_id: archive_id.to_string(),
        });
    }
    let candidate = archive_dir.join(archive_id);
    let meta = fs::symlink_metadata(&candidate).map_err(|e| WhiteboardError::ArchiveUnavailable {
        archive_id: archive_id.to_string(),
        reason: e.to_string(),
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(WhiteboardError::UnsafeArchivePath {
            archive_id: archive_id.to_string(),
        });
    }
    let canon_dir = fs::canonicalize(archive_dir).map_err(|e| WhiteboardError::ArchiveUnavailable {
        archive_id: archive_id.to_string(),
        reason: e.to_string(),
    })?;
    let canon_file = fs::canonicalize(&candidate).map_err(|e| WhiteboardError::ArchiveUnavailable {
        archive_id: archive_id.to_string(),
        reason: e.to_string(),
    })?;
    if canon_file.parent() != Some(canon_dir.as_path()) {
        return Err(WhiteboardError::UnsafeArchivePath {
            archive_id: archive_id.to_string(),
        });
    }

    let raw = fs::read(&canon_file).map_err(|e| WhiteboardError::ArchiveUnavailable {
        archive_id: archive_id.to_string(),
        reason: e.to_string(),
    })?;
    let messages: Vec<CompactionMessage> =
        serde_json::from_slice(&raw).map_err(|e| WhiteboardError::ArchiveUnavailable {
            archive_id: archive_id.to_string(),
            reason: e.to_string(),
        })?;
    let Some(msg) = messages.get(message_index) else {
        return Err(WhiteboardError::InvalidOffset {
            offset: message_index,
        });
    };
    let mut rendered_map = BTreeMap::new();
    rendered_map.insert("role", json!(msg.role));
    rendered_map.insert("text", json!(truncate_utf8_bytes(&msg.text, 256 * 1024)));
    if msg.image_count > 0 {
        rendered_map.insert(
            "media_note",
            json!(format!(
                "[{} binary image attachment(s) omitted; inspect saved observation artifact]",
                msg.image_count
            )),
        );
    }
    let serialized = serde_json::to_string_pretty(&rendered_map).unwrap_or_default();
    let chars: Vec<char> = serialized.chars().collect();
    if offset > chars.len() {
        return Err(WhiteboardError::InvalidOffset { offset });
    }
    let end = (offset + WHITEBOARD_PAGE_CHARS).min(chars.len());
    let content: String = chars[offset..end].iter().collect();
    let next_offset = if end < chars.len() { Some(end) } else { None };
    let next_message_index = if next_offset.is_none() && message_index + 1 < messages.len() {
        Some(message_index + 1)
    } else {
        None
    };

    Ok(RecallContextPage {
        archive_id: archive_id.to_string(),
        message_index,
        content,
        next_offset,
        next_message_index,
        historical: true,
    })
}
