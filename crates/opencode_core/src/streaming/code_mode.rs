//! Code Mode `execute` script flattener (`OC-F06`).
//!
//! Collapses consecutive identical inner tool calls (`repeat_count`), exits
//! early as soon as distinct collapsed rows exceed [`FLATTEN_THRESHOLD`] (`10`)
//! to avoid `O(N)` cloning on giant fan-out scripts, and attaches trailing
//! output images to the last completed row.

use serde::{Deserialize, Serialize};

/// Maximum distinct collapsed tool rows before keeping the script as a single `ScriptCard`.
pub const FLATTEN_THRESHOLD: usize = 10;

/// Lifecycle status of an inner tool call executed inside a Code Mode script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InnerToolStatus {
    Pending,
    Running,
    Completed,
    Errored,
    Stopped,
}

/// Single inner tool invocation recorded in an `execute` script's metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InnerToolCall {
    pub id: String,
    pub tool_name: String,
    pub args_summary: String,
    pub status: InnerToolStatus,
    pub output_preview: Option<String>,
}

/// Input payload representing a Code Mode `execute` tool part.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecuteScriptPart {
    pub is_streaming: bool,
    pub tool_calls: Vec<InnerToolCall>,
    pub images: Vec<String>,
    pub runtime_error: Option<String>,
}

/// Consecutive identical inner calls collapsed into a single native timeline row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollapsedToolRow {
    pub tool_name: String,
    pub args_summary: String,
    pub status: InnerToolStatus,
    pub repeat_count: usize,
    pub last_id: String,
    pub output_preview: Option<String>,
    pub images: Vec<String>,
}

/// Rendering decision emitted by [`CodeModeFlattener::flatten`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlattenedExecute {
    Flattened {
        rows: Vec<CollapsedToolRow>,
        runtime_error: Option<String>,
    },
    ScriptCard {
        total_calls: usize,
        is_streaming: bool,
        runtime_error: Option<String>,
    },
}

/// Stateless flattener for Code Mode `execute` parts.
#[derive(Debug, Clone, Copy, Default)]
pub struct CodeModeFlattener;

impl CodeModeFlattener {
    /// Flattens `part` using the standard [`FLATTEN_THRESHOLD`] (`10`).
    pub fn flatten(part: &ExecuteScriptPart) -> FlattenedExecute {
        Self::flatten_with_threshold(part, FLATTEN_THRESHOLD)
    }

    /// Flattens `part` with an explicit distinct-row threshold, short-circuiting
    /// immediately once distinct collapsed rows would exceed `threshold`.
    pub fn flatten_with_threshold(
        part: &ExecuteScriptPart,
        threshold: usize,
    ) -> FlattenedExecute {
        if part.is_streaming || part.tool_calls.is_empty() || threshold == 0 {
            return FlattenedExecute::ScriptCard {
                total_calls: part.tool_calls.len(),
                is_streaming: part.is_streaming,
                runtime_error: part.runtime_error.clone(),
            };
        }

        let mut rows: Vec<CollapsedToolRow> = Vec::with_capacity(threshold.min(part.tool_calls.len()));
        for call in &part.tool_calls {
            let norm_args = normalize_args_summary(&call.args_summary);
            if let Some(last) = rows.last_mut() {
                if last.tool_name == call.tool_name
                    && last.args_summary == norm_args
                    && last.status == call.status
                {
                    last.repeat_count += 1;
                    last.last_id.clone_from(&call.id);
                    if call.output_preview.is_some() {
                        last.output_preview.clone_from(&call.output_preview);
                    }
                    continue;
                }
            }

            // Early exit BEFORE allocating row #(threshold + 1) to prevent O(N) cloning.
            if rows.len() >= threshold {
                return FlattenedExecute::ScriptCard {
                    total_calls: part.tool_calls.len(),
                    is_streaming: false,
                    runtime_error: part.runtime_error.clone(),
                };
            }

            rows.push(CollapsedToolRow {
                tool_name: call.tool_name.clone(),
                args_summary: norm_args,
                status: call.status,
                repeat_count: 1,
                last_id: call.id.clone(),
                output_preview: call.output_preview.clone(),
                images: Vec::new(),
            });
        }

        if !part.images.is_empty() {
            let target_idx = rows
                .iter()
                .rposition(|row| row.status == InnerToolStatus::Completed)
                .or_else(|| rows.len().checked_sub(1));
            if let Some(idx) = target_idx {
                rows[idx].images.clone_from(&part.images);
            }
        }

        FlattenedExecute::Flattened {
            rows,
            runtime_error: part.runtime_error.clone(),
        }
    }
}

fn normalize_args_summary(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_ws = false;
    for ch in raw.trim().chars() {
        if ch.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    out
}
