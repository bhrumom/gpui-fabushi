#![forbid(unsafe_code)]

//! OpenCode Tool I/O Runtime (`OC-F24`):
//! - Schema-guided [`ToolInputRepair`] coercing stringified JSON objects/arrays, numeric strings,
//!   and boolean strings, stripping unknown keys on closed schemas (`additionalProperties: false`),
//!   normalizing `bash`/`Bash` aliases to `shell`, and emitting `<tool-repair>` feedback notes.
//! - [`ToolOutputSpiller`] enforcing the 2,000-line / 50 KiB (`51_200` bytes) inline ceiling with
//!   clean no-trailing-newline truncation, lossless spill to `<data>/tool-output/tool_<id>.txt`,
//!   graceful fallback on disk-write error (ENOSPC / read-only dir), and 7-day (`604_800` s)
//!   retention sweep.
//! - Two-stage [`ContextPruner`] clearing stale oversized tool outputs ahead of full LLM
//!   compaction while strictly preserving user/system messages and recent tool outputs.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use thiserror::Error;

/// Maximum inline line count for tool outputs before spilling to disk.
pub const MAX_TOOL_OUTPUT_LINES: usize = 2_000;

/// Maximum inline UTF-8 byte count (50 KiB = 51,200 bytes) for tool outputs before spilling to disk.
pub const MAX_TOOL_OUTPUT_BYTES: usize = 50 * 1024;

/// Default retention window for spilled `<data>/tool-output/tool_*` files (7 days = 604,800 s).
pub const TOOL_OUTPUT_RETENTION_SECS: u64 = 7 * 24 * 60 * 60;

/// Relative subdirectory under the runtime data directory where oversized tool outputs are spilled.
pub const TOOL_OUTPUT_SUBDIR: &str = "tool-output";

/// Default number of most-recent tool outputs protected from Stage 1 context pruning.
pub const DEFAULT_PROTECT_RECENT_TOOL_OUTPUTS: usize = 4;

/// Minimum tool-output byte length eligible for Stage 1 stale context pruning.
pub const DEFAULT_MIN_PRUNE_BYTES: usize = 1_024;

// ============================================================================
// 1. Schema-Guided ToolInputRepair
// ============================================================================

/// Error returned when a tool invocation cannot be repaired to satisfy its JSON schema.
#[derive(Debug, Error, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolInputRepairError {
    #[error("schema mismatch on field '{field}': expected {expected}, got {actual}")]
    SchemaMismatch {
        field: String,
        expected: String,
        actual: String,
    },
    #[error("invalid tool input for '{tool}': {reason}")]
    InvalidInput { tool: String, reason: String },
    #[error("missing required field '{field}' for tool '{tool}'")]
    MissingRequiredField { tool: String, field: String },
}

/// Individual repair action recorded while normalizing tool name / arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRepairAction {
    pub kind: String,
    pub field: String,
    pub detail: String,
}

/// Outcome of running [`ToolInputRepair::repair_tool_input`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolRepairResult {
    pub original_tool: String,
    pub canonical_tool: String,
    pub repaired_input: Value,
    pub actions: Vec<ToolRepairAction>,
    /// `<tool-repair>...</tool-repair>` feedback block appended when any repair occurred.
    pub feedback_note: Option<String>,
}

impl ToolRepairResult {
    pub fn was_repaired(&self) -> bool {
        !self.actions.is_empty()
    }
}

/// Schema-guided tool-call input repairer and alias normalizer.
#[derive(Debug, Clone, Default)]
pub struct ToolInputRepair {
    /// Whether to strip unknown keys even when `additionalProperties` is omitted.
    pub strict_strip_unknown: bool,
}

impl ToolInputRepair {
    pub fn new() -> Self {
        Self {
            strict_strip_unknown: false,
        }
    }

    pub fn strict() -> Self {
        Self {
            strict_strip_unknown: true,
        }
    }

    /// Normalizes common model tool-name aliases (notably `bash` / `Bash` -> `shell`).
    pub fn normalize_tool_name(tool_name: &str) -> (String, Option<ToolRepairAction>) {
        let trimmed = tool_name.trim();
        match trimmed {
            "bash" | "Bash" | "BASH" | "sh" | "run_bash" => (
                "shell".to_string(),
                Some(ToolRepairAction {
                    kind: "tool_alias".to_string(),
                    field: "$tool".to_string(),
                    detail: format!("normalized alias '{trimmed}' -> 'shell'"),
                }),
            ),
            other => (other.to_string(), None),
        }
    }

    /// Repairs a raw tool call (`tool_name`, `raw_input`) against a JSON Schema `schema`.
    ///
    /// Performs:
    /// 1. Tool alias normalization (`bash`/`Bash` -> `shell`).
    /// 2. Top-level stringified JSON object decoding.
    /// 3. Field-level coercion of stringified JSON objects/arrays, numeric strings (`i64`/`f64`),
    ///    and boolean strings (`true`/`false`), recursively across nested objects and arrays.
    /// 4. Stripping unknown extra keys on closed objects (`additionalProperties: false` or strict).
    /// 5. Required field & type conformance verification, rejecting irredeemable mismatches cleanly.
    pub fn repair_tool_input(
        &self,
        tool_name: &str,
        raw_input: Value,
        schema: &Value,
    ) -> Result<ToolRepairResult, ToolInputRepairError> {
        let (canonical_tool, alias_action) = Self::normalize_tool_name(tool_name);
        let mut actions = Vec::new();
        if let Some(act) = alias_action {
            actions.push(act);
        }

        let root_val = match raw_input {
            Value::String(ref raw_s) => {
                let trimmed = raw_s.trim();
                if trimmed.is_empty() {
                    actions.push(ToolRepairAction {
                        kind: "coerce_object".to_string(),
                        field: "$".to_string(),
                        detail: "coerced empty string input into empty JSON object".to_string(),
                    });
                    Value::Object(Map::new())
                } else {
                    match serde_json::from_str::<Value>(trimmed) {
                        Ok(Value::Object(map)) => {
                            actions.push(ToolRepairAction {
                                kind: "coerce_object".to_string(),
                                field: "$".to_string(),
                                detail: "parsed stringified JSON object at root".to_string(),
                            });
                            Value::Object(map)
                        }
                        Ok(other) => {
                            return Err(ToolInputRepairError::SchemaMismatch {
                                field: "$".to_string(),
                                expected: "object".to_string(),
                                actual: value_type_name(&other).to_string(),
                            });
                        }
                        Err(err) => {
                            return Err(ToolInputRepairError::InvalidInput {
                                tool: canonical_tool,
                                reason: format!("root input string is not valid JSON object: {err}"),
                            });
                        }
                    }
                }
            }
            Value::Null => {
                actions.push(ToolRepairAction {
                    kind: "coerce_object".to_string(),
                    field: "$".to_string(),
                    detail: "coerced null input into empty JSON object".to_string(),
                });
                Value::Object(Map::new())
            }
            Value::Object(map) => Value::Object(map),
            other => {
                return Err(ToolInputRepairError::SchemaMismatch {
                    field: "$".to_string(),
                    expected: "object".to_string(),
                    actual: value_type_name(&other).to_string(),
                });
            }
        };

        let repaired_input = self.repair_value("$", root_val, schema, &canonical_tool, &mut actions)?;
        let feedback_note = format_tool_repair_feedback(&canonical_tool, &actions);

        Ok(ToolRepairResult {
            original_tool: tool_name.to_string(),
            canonical_tool,
            repaired_input,
            actions,
            feedback_note,
        })
    }

    fn repair_value(
        &self,
        path: &str,
        value: Value,
        schema: &Value,
        tool: &str,
        actions: &mut Vec<ToolRepairAction>,
    ) -> Result<Value, ToolInputRepairError> {
        let Some(schema_obj) = schema.as_object() else {
            return Ok(value);
        };

        let expected_type = schema_obj
            .get("type")
            .and_then(Value::as_str)
            .or_else(|| {
                if schema_obj.contains_key("properties") {
                    Some("object")
                } else if schema_obj.contains_key("items") {
                    Some("array")
                } else {
                    None
                }
            });

        match expected_type {
            Some("object") => self.repair_object(path, value, schema_obj, tool, actions),
            Some("array") => self.repair_array(path, value, schema_obj, tool, actions),
            Some("integer") => repair_integer(path, value, actions),
            Some("number") => repair_number(path, value, actions),
            Some("boolean") => repair_boolean(path, value, actions),
            Some("string") => repair_string(path, value, actions),
            Some("null") => {
                if value.is_null() {
                    Ok(Value::Null)
                } else {
                    Err(ToolInputRepairError::SchemaMismatch {
                        field: path.to_string(),
                        expected: "null".to_string(),
                        actual: value_type_name(&value).to_string(),
                    })
                }
            }
            _ => Ok(value),
        }
    }

    fn repair_object(
        &self,
        path: &str,
        value: Value,
        schema_obj: &Map<String, Value>,
        tool: &str,
        actions: &mut Vec<ToolRepairAction>,
    ) -> Result<Value, ToolInputRepairError> {
        let mut map = match value {
            Value::Object(m) => m,
            Value::String(ref s) => match serde_json::from_str::<Value>(s.trim()) {
                Ok(Value::Object(m)) => {
                    actions.push(ToolRepairAction {
                        kind: "coerce_object".to_string(),
                        field: path.to_string(),
                        detail: "parsed stringified JSON object".to_string(),
                    });
                    m
                }
                _ => {
                    return Err(ToolInputRepairError::SchemaMismatch {
                        field: path.to_string(),
                        expected: "object".to_string(),
                        actual: "string".to_string(),
                    });
                }
            },
            other => {
                return Err(ToolInputRepairError::SchemaMismatch {
                    field: path.to_string(),
                    expected: "object".to_string(),
                    actual: value_type_name(&other).to_string(),
                });
            }
        };

        let props = schema_obj.get("properties").and_then(Value::as_object);
        let closed_object = schema_obj
            .get("additionalProperties")
            .and_then(Value::as_bool)
            .map(|allow| !allow)
            .unwrap_or(self.strict_strip_unknown);

        if closed_object {
            if let Some(props_map) = props {
                let allowed_keys: HashSet<&str> = props_map.keys().map(String::as_str).collect();
                let mut stripped = Vec::new();
                map.retain(|k, _| {
                    let keep = allowed_keys.contains(k.as_str());
                    if !keep {
                        stripped.push(k.clone());
                    }
                    keep
                });
                stripped.sort();
                for key in stripped {
                    actions.push(ToolRepairAction {
                        kind: "strip_extra_key".to_string(),
                        field: join_field_path(path, &key),
                        detail: format!("stripped unknown key '{key}' from closed object schema"),
                    });
                }
            }
        }

        if let Some(props_map) = props {
            let keys: Vec<String> = map.keys().cloned().collect();
            for key in keys {
                if let Some(prop_schema) = props_map.get(&key) {
                    if let Some(val) = map.remove(&key) {
                        let child_path = join_field_path(path, &key);
                        let repaired =
                            self.repair_value(&child_path, val, prop_schema, tool, actions)?;
                        map.insert(key, repaired);
                    }
                }
            }
        }

        if let Some(required) = schema_obj.get("required").and_then(Value::as_array) {
            for req in required {
                if let Some(req_key) = req.as_str() {
                    let missing = match map.get(req_key) {
                        None | Some(Value::Null) => true,
                        Some(_) => false,
                    };
                    if missing {
                        return Err(ToolInputRepairError::MissingRequiredField {
                            tool: tool.to_string(),
                            field: join_field_path(path, req_key),
                        });
                    }
                }
            }
        }

        Ok(Value::Object(map))
    }

    fn repair_array(
        &self,
        path: &str,
        value: Value,
        schema_obj: &Map<String, Value>,
        tool: &str,
        actions: &mut Vec<ToolRepairAction>,
    ) -> Result<Value, ToolInputRepairError> {
        let items = match value {
            Value::Array(arr) => arr,
            Value::String(ref s) => match serde_json::from_str::<Value>(s.trim()) {
                Ok(Value::Array(arr)) => {
                    actions.push(ToolRepairAction {
                        kind: "coerce_array".to_string(),
                        field: path.to_string(),
                        detail: "parsed stringified JSON array".to_string(),
                    });
                    arr
                }
                _ => {
                    return Err(ToolInputRepairError::SchemaMismatch {
                        field: path.to_string(),
                        expected: "array".to_string(),
                        actual: "string".to_string(),
                    });
                }
            },
            other => {
                return Err(ToolInputRepairError::SchemaMismatch {
                    field: path.to_string(),
                    expected: "array".to_string(),
                    actual: value_type_name(&other).to_string(),
                });
            }
        };

        let Some(item_schema) = schema_obj.get("items") else {
            return Ok(Value::Array(items));
        };

        let mut repaired_items = Vec::with_capacity(items.len());
        for (idx, elem) in items.into_iter().enumerate() {
            let elem_path = format!("{path}[{idx}]");
            repaired_items.push(self.repair_value(&elem_path, elem, item_schema, tool, actions)?);
        }
        Ok(Value::Array(repaired_items))
    }
}

fn repair_integer(
    path: &str,
    value: Value,
    actions: &mut Vec<ToolRepairAction>,
) -> Result<Value, ToolInputRepairError> {
    match value {
        Value::Number(ref n) if n.is_i64() || n.is_u64() => Ok(value),
        Value::Number(ref n) => {
            if let Some(f) = n.as_f64() {
                if f.is_finite() && f.fract() == 0.0 && f >= (i64::MIN as f64) && f <= (i64::MAX as f64) {
                    let i = f as i64;
                    actions.push(ToolRepairAction {
                        kind: "coerce_integer".to_string(),
                        field: path.to_string(),
                        detail: format!("coerced whole float {f} -> integer {i}"),
                    });
                    return Ok(Value::Number(Number::from(i)));
                }
            }
            Err(ToolInputRepairError::SchemaMismatch {
                field: path.to_string(),
                expected: "integer".to_string(),
                actual: "number".to_string(),
            })
        }
        Value::String(ref s) => {
            let trimmed = s.trim();
            if let Ok(i) = trimmed.parse::<i64>() {
                actions.push(ToolRepairAction {
                    kind: "coerce_integer".to_string(),
                    field: path.to_string(),
                    detail: format!("coerced string '{trimmed}' -> integer {i}"),
                });
                return Ok(Value::Number(Number::from(i)));
            }
            Err(ToolInputRepairError::SchemaMismatch {
                field: path.to_string(),
                expected: "integer".to_string(),
                actual: format!("string({trimmed:?})"),
            })
        }
        other => Err(ToolInputRepairError::SchemaMismatch {
            field: path.to_string(),
            expected: "integer".to_string(),
            actual: value_type_name(&other).to_string(),
        }),
    }
}

fn repair_number(
    path: &str,
    value: Value,
    actions: &mut Vec<ToolRepairAction>,
) -> Result<Value, ToolInputRepairError> {
    match value {
        Value::Number(_) => Ok(value),
        Value::String(ref s) => {
            let trimmed = s.trim();
            if let Ok(i) = trimmed.parse::<i64>() {
                actions.push(ToolRepairAction {
                    kind: "coerce_number".to_string(),
                    field: path.to_string(),
                    detail: format!("coerced string '{trimmed}' -> number {i}"),
                });
                return Ok(Value::Number(Number::from(i)));
            }
            if let Ok(f) = trimmed.parse::<f64>() {
                if let Some(num) = Number::from_f64(f) {
                    actions.push(ToolRepairAction {
                        kind: "coerce_number".to_string(),
                        field: path.to_string(),
                        detail: format!("coerced string '{trimmed}' -> number {f}"),
                    });
                    return Ok(Value::Number(num));
                }
            }
            Err(ToolInputRepairError::SchemaMismatch {
                field: path.to_string(),
                expected: "number".to_string(),
                actual: format!("string({trimmed:?})"),
            })
        }
        other => Err(ToolInputRepairError::SchemaMismatch {
            field: path.to_string(),
            expected: "number".to_string(),
            actual: value_type_name(&other).to_string(),
        }),
    }
}

fn repair_boolean(
    path: &str,
    value: Value,
    actions: &mut Vec<ToolRepairAction>,
) -> Result<Value, ToolInputRepairError> {
    match value {
        Value::Bool(_) => Ok(value),
        Value::String(ref s) => {
            let lowered = s.trim().to_ascii_lowercase();
            if let Ok(b) = lowered.parse::<bool>() {
                actions.push(ToolRepairAction {
                    kind: "coerce_boolean".to_string(),
                    field: path.to_string(),
                    detail: format!("coerced string '{s}' -> bool {b}"),
                });
                return Ok(Value::Bool(b));
            }
            Err(ToolInputRepairError::SchemaMismatch {
                field: path.to_string(),
                expected: "boolean".to_string(),
                actual: format!("string({s:?})"),
            })
        }
        other => Err(ToolInputRepairError::SchemaMismatch {
            field: path.to_string(),
            expected: "boolean".to_string(),
            actual: value_type_name(&other).to_string(),
        }),
    }
}

fn repair_string(
    path: &str,
    value: Value,
    actions: &mut Vec<ToolRepairAction>,
) -> Result<Value, ToolInputRepairError> {
    match value {
        Value::String(_) => Ok(value),
        Value::Number(n) => {
            let s = n.to_string();
            actions.push(ToolRepairAction {
                kind: "coerce_string".to_string(),
                field: path.to_string(),
                detail: format!("coerced number {s} -> string"),
            });
            Ok(Value::String(s))
        }
        Value::Bool(b) => {
            let s = b.to_string();
            actions.push(ToolRepairAction {
                kind: "coerce_string".to_string(),
                field: path.to_string(),
                detail: format!("coerced bool {s} -> string"),
            });
            Ok(Value::String(s))
        }
        other => Err(ToolInputRepairError::SchemaMismatch {
            field: path.to_string(),
            expected: "string".to_string(),
            actual: value_type_name(&other).to_string(),
        }),
    }
}

fn join_field_path(parent: &str, child: &str) -> String {
    if parent == "$" {
        child.to_string()
    } else {
        format!("{parent}.{child}")
    }
}

fn value_type_name(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Formats a `<tool-repair>` feedback block when one or more repair actions occurred.
pub fn format_tool_repair_feedback(canonical_tool: &str, actions: &[ToolRepairAction]) -> Option<String> {
    if actions.is_empty() {
        return None;
    }
    let notes: Vec<String> = actions
        .iter()
        .map(|a| format!("- {}: {}", a.field, a.detail))
        .collect();
    Some(format!(
        "<tool-repair tool=\"{canonical_tool}\">\n{}\n</tool-repair>",
        notes.join("\n")
    ))
}

// ============================================================================
// 2. ToolOutput Truncation (2,000 lines / 50 KiB) & Spill-to-Disk + 7-Day Sweep
// ============================================================================

/// Outcome of bounding and optionally spilling a tool output to `<data>/tool-output/tool_<id>.txt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutputResult {
    /// Bounded preview string (never exceeds `max_lines` / `max_bytes`, and has no trailing newline
    /// when truncated).
    pub preview: String,
    /// Complete model-facing text (equals `preview` when inline; includes spill pointer footer when
    /// spilled to disk).
    pub text_for_model: String,
    pub truncated: bool,
    pub original_lines: usize,
    pub original_bytes: usize,
    pub spill_path: Option<PathBuf>,
    pub spill_error: Option<String>,
}

/// Summary returned by [`sweep_expired_tool_outputs`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutputSweepReport {
    pub scanned: usize,
    pub removed: usize,
    pub bytes_freed: u64,
}

/// Truncates `text` to at most `max_lines` lines and `max_bytes` UTF-8 bytes (whichever hits first).
///
/// - When `text` already satisfies both limits, returns `(text.to_string(), false)` unmodified.
/// - When truncated, preserves valid UTF-8 boundaries and strips any trailing `\r`/`\n` so the
///   truncated preview never ends with a trailing newline.
pub fn truncate_tool_output(text: &str, max_lines: usize, max_bytes: usize) -> (String, bool) {
    let max_lines = max_lines.max(1);
    let max_bytes = max_bytes.max(1);

    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= max_lines && text.len() <= max_bytes {
        return (text.to_string(), false);
    }

    let mut out_lines: Vec<&str> = Vec::with_capacity(lines.len().min(max_lines));
    let mut used_bytes = 0usize;

    for (idx, line) in lines.iter().enumerate() {
        if idx >= max_lines {
            break;
        }
        let sep_bytes = usize::from(!out_lines.is_empty());
        let line_bytes = line.len();
        if used_bytes + sep_bytes + line_bytes > max_bytes {
            if out_lines.is_empty() {
                let cut = utf8_floor_boundary(line, max_bytes);
                out_lines.push(&line[..cut]);
            }
            break;
        }
        out_lines.push(line);
        used_bytes += sep_bytes + line_bytes;
    }

    let mut preview = out_lines.join("\n");
    while preview.ends_with('\n') || preview.ends_with('\r') {
        preview.pop();
    }
    (preview, true)
}

fn utf8_floor_boundary(s: &str, max_bytes: usize) -> usize {
    let mut cut = max_bytes.min(s.len());
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    cut
}

fn sanitize_tool_id(tool_id: &str) -> String {
    let cleaned: String = tool_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if cleaned.is_empty() {
        uuid::Uuid::new_v4().simple().to_string()
    } else {
        cleaned
    }
}

/// Manages 2,000-line / 50 KiB inline bounding, lossless disk spilling to `<data>/tool-output/`,
/// and 7-day retention cleanup.
#[derive(Debug, Clone)]
pub struct ToolOutputSpiller {
    pub data_dir: PathBuf,
    pub max_lines: usize,
    pub max_bytes: usize,
    pub retention: Duration,
}

impl ToolOutputSpiller {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            max_lines: MAX_TOOL_OUTPUT_LINES,
            max_bytes: MAX_TOOL_OUTPUT_BYTES,
            retention: Duration::from_secs(TOOL_OUTPUT_RETENTION_SECS),
        }
    }

    pub fn with_limits(mut self, max_lines: usize, max_bytes: usize) -> Self {
        self.max_lines = max_lines.max(1);
        self.max_bytes = max_bytes.max(1);
        self
    }

    pub fn with_retention(mut self, retention: Duration) -> Self {
        self.retention = retention;
        self
    }

    pub fn spill_dir(&self) -> PathBuf {
        self.data_dir.join(TOOL_OUTPUT_SUBDIR)
    }

    /// Bounds `raw_output` inline or spills the full payload to `<data>/tool-output/tool_<id>.txt`.
    ///
    /// If disk persistence fails (read-only dir, ENOSPC, permissions), logs a warning and returns
    /// the bounded preview cleanly without failing the tool turn.
    pub fn process(&self, tool_id: &str, raw_output: &str) -> ToolOutputResult {
        let original_lines = raw_output.lines().count();
        let original_bytes = raw_output.len();
        let (preview, truncated) = truncate_tool_output(raw_output, self.max_lines, self.max_bytes);

        if !truncated {
            return ToolOutputResult {
                text_for_model: preview.clone(),
                preview,
                truncated: false,
                original_lines,
                original_bytes,
                spill_path: None,
                spill_error: None,
            };
        }

        let spill_dir = self.spill_dir();
        let file_name = format!("tool_{}.txt", sanitize_tool_id(tool_id));
        let target_path = spill_dir.join(file_name);

        match fs::create_dir_all(&spill_dir).and_then(|_| fs::write(&target_path, raw_output.as_bytes())) {
            Ok(()) => {
                let text_for_model = format!(
                    "{preview}\n\n[Tool output truncated at {} lines / {} bytes; full output ({original_lines} lines, {original_bytes} bytes) spilled to {}]",
                    self.max_lines,
                    self.max_bytes,
                    target_path.display()
                );
                ToolOutputResult {
                    preview,
                    text_for_model,
                    truncated: true,
                    original_lines,
                    original_bytes,
                    spill_path: Some(target_path),
                    spill_error: None,
                }
            }
            Err(err) => {
                tracing::warn!(
                    path = %target_path.display(),
                    error = %err,
                    "ToolOutput spill write failed; returning bounded preview only"
                );
                let text_for_model = format!(
                    "{preview}\n\n[Tool output truncated at {} lines / {} bytes ({original_lines} lines, {original_bytes} bytes total); disk spill unavailable: {err}]",
                    self.max_lines, self.max_bytes
                );
                ToolOutputResult {
                    preview,
                    text_for_model,
                    truncated: true,
                    original_lines,
                    original_bytes,
                    spill_path: None,
                    spill_error: Some(err.to_string()),
                }
            }
        }
    }

    /// Removes `<data>/tool-output/tool_*` spill files older than `self.retention` (7 days default).
    pub fn sweep_expired(&self, now: SystemTime) -> ToolOutputSweepReport {
        sweep_expired_tool_outputs(&self.data_dir, now, self.retention)
    }
}

/// Sweeps `<data_dir>/tool-output/tool_*` files older than `retention` relative to `now`.
pub fn sweep_expired_tool_outputs(
    data_dir: &Path,
    now: SystemTime,
    retention: Duration,
) -> ToolOutputSweepReport {
    let dir = data_dir.join(TOOL_OUTPUT_SUBDIR);
    let Ok(entries) = fs::read_dir(&dir) else {
        return ToolOutputSweepReport::default();
    };

    let mut report = ToolOutputSweepReport::default();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !name.starts_with("tool_") {
            continue;
        }
        report.scanned += 1;
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
        if age >= retention {
            let len = meta.len();
            if fs::remove_file(&path).is_ok() {
                report.removed += 1;
                report.bytes_freed += len;
            }
        }
    }
    report
}

// ============================================================================
// 3. Two-Stage Stale Tool-Output Context Pruner (Ahead of Full Compaction)
// ============================================================================

/// Lightweight message representation for 2-stage stale tool-output context pruning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrunableMessage {
    pub id: String,
    pub role: String,
    pub tool_name: Option<String>,
    pub content: String,
    pub already_pruned: bool,
}

/// Configuration for [`ContextPruner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPrunerConfig {
    /// Target estimated token ceiling after Stage 1 pruning before escalating to full compaction.
    pub compaction_trigger_tokens: usize,
    /// Number of most-recent tool-output messages always kept intact.
    pub protect_recent_tool_outputs: usize,
    /// Minimum byte size for a stale tool output to be cleared during Stage 1.
    pub min_prune_bytes: usize,
}

impl Default for ContextPrunerConfig {
    fn default() -> Self {
        Self {
            compaction_trigger_tokens: 96_000,
            protect_recent_tool_outputs: DEFAULT_PROTECT_RECENT_TOOL_OUTPUTS,
            min_prune_bytes: DEFAULT_MIN_PRUNE_BYTES,
        }
    }
}

/// Report describing Stage 1 stale tool-output pruning and whether Stage 2 full compaction is needed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPruneReport {
    pub stage1_pruned_count: usize,
    pub bytes_reclaimed: usize,
    pub estimated_tokens_before: usize,
    pub estimated_tokens_after: usize,
    /// `true` iff estimated tokens still exceed `compaction_trigger_tokens` after Stage 1 pruning.
    pub needs_full_compaction: bool,
}

/// Two-stage context pruner:
/// - **Stage 1**: Clears stale bulky tool outputs (`role == "tool"`) oldest-first while preserving
///   every `user`/`system` message and the most recent `protect_recent_tool_outputs` tool results.
/// - **Stage 2**: Signals `needs_full_compaction = true` only when Stage 1 alone did not bring
///   context back below `compaction_trigger_tokens`.
#[derive(Debug, Clone)]
pub struct ContextPruner {
    pub config: ContextPrunerConfig,
}

impl ContextPruner {
    pub fn new(config: ContextPrunerConfig) -> Self {
        Self { config }
    }

    pub fn estimate_tokens(messages: &[PrunableMessage]) -> usize {
        messages
            .iter()
            .map(|m| m.content.len().div_ceil(4).max(1) + 4)
            .sum()
    }

    /// Runs Stage 1 stale tool-output pruning in-place and returns the Stage 2 compaction decision.
    pub fn prune_stale_tool_outputs(&self, messages: &mut [PrunableMessage]) -> ContextPruneReport {
        let estimated_tokens_before = Self::estimate_tokens(messages);
        if estimated_tokens_before <= self.config.compaction_trigger_tokens {
            return ContextPruneReport {
                stage1_pruned_count: 0,
                bytes_reclaimed: 0,
                estimated_tokens_before,
                estimated_tokens_after: estimated_tokens_before,
                needs_full_compaction: false,
            };
        }

        let tool_indices: Vec<usize> = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role.eq_ignore_ascii_case("tool"))
            .map(|(i, _)| i)
            .collect();

        let keep_recent = self.config.protect_recent_tool_outputs;
        let prunable_cutoff = tool_indices.len().saturating_sub(keep_recent);

        let mut pruned_count = 0usize;
        let mut bytes_reclaimed = 0usize;
        let mut current_tokens = estimated_tokens_before;

        for &idx in tool_indices.iter().take(prunable_cutoff) {
            if current_tokens <= self.config.compaction_trigger_tokens {
                break;
            }
            let msg = &mut messages[idx];
            if msg.already_pruned || msg.content.len() < self.config.min_prune_bytes {
                continue;
            }
            // Never prune user/system/assistant messages (defense-in-depth).
            if !msg.role.eq_ignore_ascii_case("tool") {
                continue;
            }
            let old_len = msg.content.len();
            let tool_label = msg.tool_name.as_deref().unwrap_or("tool");
            let replacement = format!(
                "[Old tool output cleared by context pruner: tool={tool_label}, {old_len} bytes omitted]"
            );
            if replacement.len() >= old_len {
                continue;
            }
            let saved_bytes = old_len - replacement.len();
            msg.content = replacement;
            msg.already_pruned = true;
            pruned_count += 1;
            bytes_reclaimed += saved_bytes;
            current_tokens = Self::estimate_tokens(messages);
        }

        ContextPruneReport {
            stage1_pruned_count: pruned_count,
            bytes_reclaimed,
            estimated_tokens_before,
            estimated_tokens_after: current_tokens,
            needs_full_compaction: current_tokens > self.config.compaction_trigger_tokens,
        }
    }
}
