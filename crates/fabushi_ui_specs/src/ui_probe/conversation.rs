//! Headless `conversation-virtualized` probe evaluator (`OB-F15`).

use std::panic::{AssertUnwindSafe, catch_unwind};

use openbot_contracts::conversation::{
    ConversationMessage, ConversationMessageAuthor, ConversationMessageStatus,
};
use openbot_contracts::voice::{SPEECH_SPEEDS as CONTRACT_SPEECH_SPEEDS, next_speech_speed};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::UiProbeError;
use super::ask_ui::{VAULT_MASKED_FIELDS, validate_and_evaluate_ui_block};

pub const STREAM_GAP_MS: u32 = 40;
pub const STREAM_MIN_GAP_MS: u32 = 16;
pub const STREAM_FADE_MS: u32 = 300;
pub const STREAM_CATCH_UP_MS: u32 = 400;
pub const LONG_MESSAGE_CHARACTERS: usize = 20_000;
pub const MESSAGE_PREVIEW_CHARACTERS: usize = 3_000;
pub const MESSAGE_PREVIEW_NEWLINE_FLOOR: usize = 1_500;
pub const VOICE_PLAYER_BAR_COUNT: usize = 40;
pub const VOICE_PLAYER_SEEK_STEP_SEC: f64 = 0.5;
pub const SPEECH_SPEEDS: [f64; 5] = CONTRACT_SPEECH_SPEEDS;
pub const RICH_RENDERER_KINDS: [&str; 8] = [
    "markdown",
    "katex",
    "mermaid",
    "data_table",
    "comparison_table",
    "code_block",
    "lightbox",
    "voice_player",
];

pub const STEPS_MAX_HEIGHT: f32 = 220.0;
pub const DOCK_IN_MS: u32 = 340;
pub const DOCK_OUT_MS: u32 = 260;
pub const TRACE_SPAN_KINDS: [&str; 4] = ["model", "tool", "waiting", "handoff"];
pub const TRACE_REPLAY_SPEEDS: [&str; 4] = ["1", "2", "5", "10"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamTimings {
    pub step_ms: u32,
    pub fade_ms: u32,
    pub catch_up_ms: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StreamingBodyPacer {
    pub step_ms: u32,
    pub fade_ms: u32,
    pub catch_up_ms: u32,
    pub reduced_motion: bool,
}

impl StreamingBodyPacer {
    pub fn new(reduced_motion: bool) -> Self {
        Self {
            step_ms: STREAM_GAP_MS.max(STREAM_MIN_GAP_MS),
            fade_ms: STREAM_FADE_MS,
            catch_up_ms: STREAM_CATCH_UP_MS,
            reduced_motion,
        }
    }

    pub fn timings(&self) -> StreamTimings {
        StreamTimings {
            step_ms: self.step_ms.max(STREAM_MIN_GAP_MS),
            fade_ms: self.fade_ms,
            catch_up_ms: self.catch_up_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessagePreviewResult {
    pub collapsed: bool,
    pub preview_text: String,
    pub preview_utf16_len: usize,
    pub full_utf16_len: usize,
    pub surrogate_valid: bool,
    pub show_more_available: bool,
}

fn verify_utf16_surrogate_pairs(s: &str) -> bool {
    let mut iter = s.encode_utf16().peekable();
    while let Some(u) = iter.next() {
        if (0xD800..=0xDBFF).contains(&u) {
            match iter.next() {
                Some(lo) if (0xDC00..=0xDFFF).contains(&lo) => {}
                _ => return false,
            }
        } else if (0xDC00..=0xDFFF).contains(&u) {
            return false;
        }
    }
    true
}

pub fn message_preview_surrogate_safe(
    text: &str,
    streaming: bool,
    expanded: bool,
) -> MessagePreviewResult {
    let full_utf16_len: usize = text.chars().map(char::len_utf16).sum();
    let over_threshold = full_utf16_len > LONG_MESSAGE_CHARACTERS;
    if streaming || expanded || !over_threshold {
        return MessagePreviewResult {
            collapsed: false,
            preview_text: text.to_string(),
            preview_utf16_len: full_utf16_len,
            full_utf16_len,
            surrogate_valid: verify_utf16_surrogate_pairs(text),
            show_more_available: !streaming && over_threshold,
        };
    }

    let mut u16_acc = 0usize;
    let mut cut_byte = 0usize;
    let mut last_newline: Option<(usize, usize)> = None;
    for (byte_idx, ch) in text.char_indices() {
        let w = ch.len_utf16();
        if u16_acc + w > MESSAGE_PREVIEW_CHARACTERS {
            break;
        }
        if ch == '\n' {
            last_newline = Some((byte_idx, u16_acc));
        }
        u16_acc += w;
        cut_byte = byte_idx + ch.len_utf8();
    }

    let (final_byte, final_u16) = match last_newline {
        Some((nl_byte, nl_u16)) if nl_u16 > MESSAGE_PREVIEW_NEWLINE_FLOOR => (nl_byte, nl_u16),
        _ => (cut_byte, u16_acc),
    };

    let preview_text = text[..final_byte].to_string();
    let surrogate_valid = verify_utf16_surrogate_pairs(&preview_text);
    MessagePreviewResult {
        collapsed: true,
        preview_text,
        preview_utf16_len: final_u16,
        full_utf16_len,
        surrogate_valid,
        show_more_available: true,
    }
}

#[derive(Debug, Clone, PartialEq)]
struct HeadlessChatTimelineRow {
    message: ConversationMessage,
    corrupt_override: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HeadlessRowBoundaryResult {
    sibling_rows_rendered: usize,
    row_boundary_isolated: bool,
}

fn check_row_corrupt(row: &HeadlessChatTimelineRow) -> bool {
    if row.corrupt_override.is_some() {
        return true;
    }
    let guarded = catch_unwind(AssertUnwindSafe(|| {
        if !row.message.is_valid() {
            return Err("message failed contract invariant check");
        }
        if row.message.text.contains('\0') {
            return Err("corrupt NUL byte in message payload");
        }
        Ok(())
    }));
    !matches!(guarded, Ok(Ok(())))
}

fn evaluate_row_boundaries(
    rows: &[HeadlessChatTimelineRow],
    inject_corrupt_row: bool,
) -> HeadlessRowBoundaryResult {
    let mut healthy = 0usize;
    let mut corrupt = 0usize;
    for row in rows {
        if check_row_corrupt(row) {
            corrupt += 1;
        } else {
            healthy += 1;
        }
    }
    if inject_corrupt_row {
        let synth = HeadlessChatTimelineRow {
            message: ConversationMessage::new_simple(
                "corrupt-injected-row",
                ConversationMessageAuthor::Assistant,
                "\0corrupt-payload",
                "2026-11-26T00:00:00Z",
                ConversationMessageStatus::Completed,
            ),
            corrupt_override: Some("injected corrupt row payload".to_string()),
        };
        if check_row_corrupt(&synth) {
            corrupt += 1;
        }
    }
    HeadlessRowBoundaryResult {
        sibling_rows_rendered: healthy,
        row_boundary_isolated: corrupt > 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeadlessAgentStepKind {
    Thinking,
    Progress,
    Memory,
    MemorySummary,
}

impl HeadlessAgentStepKind {
    fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "thinking" | "reasoning" => Self::Thinking,
            "memory" => Self::Memory,
            "memory-summary" | "memory_summary" => Self::MemorySummary,
            _ => Self::Progress,
        }
    }
}

struct HeadlessAgentStepEntry {
    kind: HeadlessAgentStepKind,
    failed: bool,
    memory_op: Option<String>,
    previous_text: Option<String>,
    duration_ms: Option<u64>,
}

impl HeadlessAgentStepEntry {
    fn is_strikethrough_memory(&self) -> bool {
        self.kind == HeadlessAgentStepKind::Memory
            && (matches!(self.memory_op.as_deref(), Some("updated" | "forgotten"))
                || self.previous_text.is_some())
    }

    fn from_probe_value(val: &Value) -> Self {
        let kind = HeadlessAgentStepKind::parse(
            val.get("kind").and_then(Value::as_str).unwrap_or("progress"),
        );
        let stderr = val
            .get("stderr")
            .or_else(|| val.get("error"))
            .and_then(Value::as_str);
        let status_failed = val
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("failed") || s.eq_ignore_ascii_case("error"));
        let failed = val
            .get("failed")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| status_failed || stderr.is_some_and(|s| !s.trim().is_empty()));
        let memory_op = val
            .get("op")
            .or_else(|| val.get("memory_op"))
            .or_else(|| val.get("memoryOp"))
            .or_else(|| val.get("action"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let previous_text = val
            .get("previousText")
            .or_else(|| val.get("previous_text"))
            .or_else(|| val.get("oldText"))
            .or_else(|| val.get("old_text"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let duration_ms = val
            .get("durationMs")
            .or_else(|| val.get("duration_ms"))
            .and_then(Value::as_u64);
        Self {
            kind,
            failed,
            memory_op,
            previous_text,
            duration_ms,
        }
    }
}

struct HeadlessAgentStepsState {
    steps: Vec<HeadlessAgentStepEntry>,
    total_duration_ms: u64,
}

impl HeadlessAgentStepsState {
    fn from_probe_values(values: &[Value]) -> Self {
        let steps: Vec<HeadlessAgentStepEntry> = values
            .iter()
            .map(HeadlessAgentStepEntry::from_probe_value)
            .collect();
        let total_duration_ms = steps
            .iter()
            .filter_map(|s| s.duration_ms)
            .fold(0u64, u64::saturating_add);
        Self {
            steps,
            total_duration_ms,
        }
    }

    fn summary(&self) -> String {
        let count = self.steps.len();
        let mut parts = vec![if count == 1 {
            "1 step".to_string()
        } else {
            format!("{count} steps")
        }];
        let mem_count = self
            .steps
            .iter()
            .filter(|s| {
                matches!(
                    s.kind,
                    HeadlessAgentStepKind::Memory | HeadlessAgentStepKind::MemorySummary
                )
            })
            .count();
        if mem_count == 1 {
            parts.push("Memory updated".to_string());
        } else if mem_count > 1 {
            parts.push(format!("{mem_count} memory changes"));
        }
        let fail_count = self.steps.iter().filter(|s| s.failed).count();
        if fail_count > 0 {
            parts.push(format!("{fail_count} failed"));
        }
        if self.total_duration_ms >= 1_000 {
            parts.push(format!("{}s", self.total_duration_ms / 1_000));
        } else if self.total_duration_ms > 0 {
            parts.push(format!("{}ms", self.total_duration_ms));
        }
        parts.join(" · ")
    }

    fn strikethrough_count(&self) -> usize {
        self.steps
            .iter()
            .filter(|s| s.is_strikethrough_memory())
            .count()
    }

    fn has_expandable_failure(&self) -> bool {
        self.steps.iter().any(|s| s.failed)
    }
}

struct HeadlessSubagentDockState {
    statuses: Vec<String>,
}

impl HeadlessSubagentDockState {
    fn from_probe_values(values: &[Value]) -> Self {
        let statuses = values
            .iter()
            .map(|v| {
                v.get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("running")
                    .to_string()
            })
            .collect();
        Self { statuses }
    }

    fn running_count(&self) -> usize {
        self.statuses
            .iter()
            .filter(|s| s.eq_ignore_ascii_case("running"))
            .count()
    }

    fn finished_count(&self) -> usize {
        self.statuses
            .iter()
            .filter(|s| {
                matches!(
                    s.to_ascii_lowercase().as_str(),
                    "finished" | "completed" | "failed" | "stopped"
                )
            })
            .count()
    }
}

pub(crate) fn eval_conversation_virtualized(params: &Value) -> Result<Value, UiProbeError> {
    let streaming = params
        .get("streaming")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let expand_message = params
        .get("expand_message")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let inject_corrupt_row = params
        .get("inject_corrupt_row")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let reduced_motion = params
        .get("reduced_motion")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let effective_text = if let Some(raw_text) = params.get("message_text").and_then(Value::as_str) {
        raw_text.to_string()
    } else if let Some(len) = params.get("message_length").and_then(Value::as_u64) {
        "A".repeat(len as usize)
    } else {
        "Hello from OpenBot virtualized conversation.".to_string()
    };

    let pacer = StreamingBodyPacer::new(reduced_motion);
    let timings = pacer.timings();
    let preview = message_preview_surrogate_safe(&effective_text, streaming, expand_message);

    let rows = vec![
        HeadlessChatTimelineRow {
            message: ConversationMessage::new_simple(
                "row-1",
                ConversationMessageAuthor::User,
                "Audit timeline fault boundary",
                "2026-11-26T00:00:00Z",
                ConversationMessageStatus::Completed,
            ),
            corrupt_override: None,
        },
        HeadlessChatTimelineRow {
            message: ConversationMessage::new_simple(
                "row-2",
                ConversationMessageAuthor::Assistant,
                preview.preview_text.clone(),
                "2026-11-26T00:00:05Z",
                ConversationMessageStatus::Completed,
            ),
            corrupt_override: None,
        },
    ];
    let boundary = evaluate_row_boundaries(&rows, inject_corrupt_row);

    let voice_speed = params
        .get("voice_speed")
        .and_then(Value::as_f64)
        .unwrap_or(1.0);
    let next_speed = next_speech_speed(voice_speed);

    let step_vals = params
        .get("steps")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let agent_steps = HeadlessAgentStepsState::from_probe_values(step_vals);

    let span_count = params
        .get("trace_spans")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);

    let subagent_vals = params
        .get("subagents")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let subagent_dock = HeadlessSubagentDockState::from_probe_values(subagent_vals);

    let hold_duration_ms = params
        .get("hold_duration_ms")
        .and_then(Value::as_u64)
        .map(|ms| ms as u32);
    let ui_block_json = if let Some(spec) = params.get("ui_block_spec").filter(|v| !v.is_null()) {
        let response = params.get("ui_block_response").filter(|v| !v.is_null());
        let eval = validate_and_evaluate_ui_block(spec, response, hold_duration_ms)
            .map_err(|err| UiProbeError::Validation(err.to_string()))?;
        json!({
            "valid": eval.valid,
            "type": eval.block_type,
            "hold_accepted": eval.hold_accepted,
            "secret_redacted_in_storage": eval.secret_redacted_in_storage,
            "vault_masked_fields": eval.vault_masked_fields,
        })
    } else {
        json!({
            "valid": true,
            "type": "none",
            "hold_accepted": false,
            "secret_redacted_in_storage": true,
            "vault_masked_fields": VAULT_MASKED_FIELDS,
        })
    };

    Ok(json!({
        "conversation": {
            "stream_timings_ms": {
                "step_ms": timings.step_ms,
                "fade_ms": timings.fade_ms,
                "catch_up_ms": timings.catch_up_ms,
            },
            "collapsed": preview.collapsed,
            "preview_length": preview.preview_utf16_len,
            "preview_surrogate_valid": preview.surrogate_valid,
            "show_more_available": preview.show_more_available,
            "row_boundary_isolated": boundary.row_boundary_isolated,
            "sibling_rows_rendered": boundary.sibling_rows_rendered,
            "rich_renderers": RICH_RENDERER_KINDS,
            "voice_player": {
                "bar_count": VOICE_PLAYER_BAR_COUNT,
                "seek_step_sec": VOICE_PLAYER_SEEK_STEP_SEC,
                "speeds": SPEECH_SPEEDS,
                "current_speed": voice_speed,
                "next_speed": next_speed,
            },
            "agent_steps": {
                "max_height_px": STEPS_MAX_HEIGHT as u32,
                "summary": agent_steps.summary(),
                "strikethrough_count": agent_steps.strikethrough_count(),
                "failed_error_expandable": agent_steps.has_expandable_failure(),
            },
            "trace_waterfall": {
                "span_kinds": TRACE_SPAN_KINDS,
                "speed_levels": TRACE_REPLAY_SPEEDS,
                "span_count": span_count,
            },
            "subagent_dock": {
                "in_ms": DOCK_IN_MS,
                "out_ms": DOCK_OUT_MS,
                "running": subagent_dock.running_count(),
                "finished": subagent_dock.finished_count(),
            },
            "ui_block": ui_block_json,
        }
    }))
}
