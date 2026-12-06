#![forbid(unsafe_code)]

//! OpenCode Tool I/O Runtime (`OC-F24`):
//! - Schema-guided [`ToolInputRepair`] coercing stringified JSON objects/arrays, numeric strings,
//!   and boolean strings, stripping unknown keys on closed schemas, normalizing tool aliases,
//!   and emitting `<tool-repair>` feedback notes.
//! - [`ToolOutputSpiller`] enforcing the 2,000-line / 50 KiB inline ceiling with lossless spill
//!   to `<data>/tool-output/tool_<id>.txt` and 7-day retention sweep.
//! - Two-stage [`ContextPruner`] with O(M) incremental token accounting.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use thiserror::Error;

pub const MAX_TOOL_OUTPUT_LINES: usize = 2_000;
pub const MAX_TOOL_OUTPUT_BYTES: usize = 50 * 1024;
pub const TOOL_OUTPUT_RETENTION_SECS: u64 = 7 * 24 * 60 * 60;
pub const TOOL_OUTPUT_SUBDIR: &str = "tool-output";
pub const DEFAULT_PROTECT_RECENT_TOOL_OUTPUTS: usize = 4;
pub const DEFAULT_MIN_PRUNE_BYTES: usize = 1_024;

// ============================================================================
// 1. Schema-Guided ToolInputRepair
// ============================================================================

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRepairAction {
    pub kind: String,
    pub field: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolRepairResult {
    pub original_tool: String,
    pub canonical_tool: String,
    pub repaired_input: Value,
    pub actions: Vec<ToolRepairAction>,
    pub feedback_note: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ToolInputRepair {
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

    pub fn repair_tool_input(
        &self,
        tool_name: &str,
        raw_input: Value,
        schema: &Value,
    ) -> Result<ToolRepairResult, ToolInputRepairError> {
        let (canonical_tool, alias_action) = Self::normalize_tool_name(tool_name);
        let mut actions: Vec<ToolRepairAction> = alias_action.into_iter().collect();

        let root_val = match raw_input {
            Value::String(ref raw_s) => {
                let trimmed = raw_s.trim();
                if trimmed.is_empty() {
                    push_action(
                        &mut actions,
                        "coerce_object",
                        "$",
                        "coerced empty string input into empty JSON object",
                    );
                    Value::Object(Map::new())
                } else {
                    match serde_json::from_str::<Value>(trimmed) {
                        Ok(Value::Object(map)) => {
                            push_action(
                                &mut actions,
                                "coerce_object",
                                "$",
                                "parsed stringified JSON object at root",
                            );
                            Value::Object(map)
                        }
                        Ok(other) => return Err(mismatch("$", "object", value_type_name(&other))),
                        Err(err) => {
                            return Err(ToolInputRepairError::InvalidInput {
                                tool: canonical_tool,
                                reason: format!(
                                    "root input string is not valid JSON object: {err}"
                                ),
                            });
                        }
                    }
                }
            }
            Value::Null => {
                push_action(
                    &mut actions,
                    "coerce_object",
                    "$",
                    "coerced null input into empty JSON object",
                );
                Value::Object(Map::new())
            }
            Value::Object(map) => Value::Object(map),
            other => return Err(mismatch("$", "object", value_type_name(&other))),
        };

        let repaired_input =
            self.repair_value("$", root_val, schema, &canonical_tool, &mut actions)?;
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
        let expected_type = schema_obj.get("type").and_then(Value::as_str).or_else(|| {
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
            Some("null") if value.is_null() => Ok(Value::Null),
            Some("null") => Err(mismatch(path, "null", value_type_name(&value))),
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
                    push_action(actions, "coerce_object", path, "parsed stringified JSON object");
                    m
                }
                _ => return Err(mismatch(path, "object", "string")),
            },
            other => return Err(mismatch(path, "object", value_type_name(&other))),
        };

        let props = schema_obj.get("properties").and_then(Value::as_object);
        let closed = schema_obj
            .get("additionalProperties")
            .and_then(Value::as_bool)
            .map(|allow| !allow)
            .unwrap_or(self.strict_strip_unknown);

        if closed {
            if let Some(props_map) = props {
                let allowed: HashSet<&str> = props_map.keys().map(String::as_str).collect();
                let mut stripped = Vec::new();
                map.retain(|k, _| {
                    let keep = allowed.contains(k.as_str());
                    if !keep {
                        stripped.push(k.clone());
                    }
                    keep
                });
                stripped.sort();
                for key in stripped {
                    push_action(
                        actions,
                        "strip_extra_key",
                        &join_field_path(path, &key),
                        format!("stripped unknown key '{key}' from closed object schema"),
                    );
                }
            }
        }

        if let Some(props_map) = props {
            let keys: Vec<String> = map.keys().cloned().collect();
            for key in keys {
                if let Some(prop_schema) = props_map.get(&key) {
                    if let Some(val) = map.remove(&key) {
                        let child = join_field_path(path, &key);
                        let repaired = self.repair_value(&child, val, prop_schema, tool, actions)?;
                        map.insert(key, repaired);
                    }
                }
            }
        }

        if let Some(required) = schema_obj.get("required").and_then(Value::as_array) {
            for req_key in required.iter().filter_map(Value::as_str) {
                if matches!(map.get(req_key), None | Some(Value::Null)) {
                    return Err(ToolInputRepairError::MissingRequiredField {
                        tool: tool.to_string(),
                        field: join_field_path(path, req_key),
                    });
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
                    push_action(actions, "coerce_array", path, "parsed stringified JSON array");
                    arr
                }
                _ => return Err(mismatch(path, "array", "string")),
            },
            other => return Err(mismatch(path, "array", value_type_name(&other))),
        };
        let Some(item_schema) = schema_obj.get("items") else {
            return Ok(Value::Array(items));
        };
        items
            .into_iter()
            .enumerate()
            .map(|(idx, elem)| {
                self.repair_value(&format!("{path}[{idx}]"), elem, item_schema, tool, actions)
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array)
    }
}

fn push_action(
    actions: &mut Vec<ToolRepairAction>,
    kind: &str,
    field: &str,
    detail: impl Into<String>,
) {
    actions.push(ToolRepairAction {
        kind: kind.to_string(),
        field: field.to_string(),
        detail: detail.into(),
    });
}

fn mismatch(field: &str, expected: &str, actual: impl Into<String>) -> ToolInputRepairError {
    ToolInputRepairError::SchemaMismatch {
        field: field.to_string(),
        expected: expected.to_string(),
        actual: actual.into(),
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
                if f.is_finite()
                    && f.fract() == 0.0
                    && f >= (i64::MIN as f64)
                    && f <= (i64::MAX as f64)
                {
                    let i = f as i64;
                    push_action(
                        actions,
                        "coerce_integer",
                        path,
                        format!("coerced whole float {f} -> integer {i}"),
                    );
                    return Ok(Value::Number(Number::from(i)));
                }
            }
            Err(mismatch(path, "integer", "number"))
        }
        Value::String(ref s) => {
            let trimmed = s.trim();
            if let Ok(i) = trimmed.parse::<i64>() {
                push_action(
                    actions,
                    "coerce_integer",
                    path,
                    format!("coerced string '{trimmed}' -> integer {i}"),
                );
                return Ok(Value::Number(Number::from(i)));
            }
            Err(mismatch(path, "integer", format!("string({trimmed:?})")))
        }
        other => Err(mismatch(path, "integer", value_type_name(&other))),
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
                push_action(
                    actions,
                    "coerce_number",
                    path,
                    format!("coerced string '{trimmed}' -> number {i}"),
                );
                return Ok(Value::Number(Number::from(i)));
            }
            if let Some(num) = trimmed.parse::<f64>().ok().and_then(Number::from_f64) {
                push_action(
                    actions,
                    "coerce_number",
                    path,
                    format!("coerced string '{trimmed}' -> number {num}"),
                );
                return Ok(Value::Number(num));
            }
            Err(mismatch(path, "number", format!("string({trimmed:?})")))
        }
        other => Err(mismatch(path, "number", value_type_name(&other))),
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
            if let Ok(b) = s.trim().to_ascii_lowercase().parse::<bool>() {
                push_action(
                    actions,
                    "coerce_boolean",
                    path,
                    format!("coerced string '{s}' -> bool {b}"),
                );
                return Ok(Value::Bool(b));
            }
            Err(mismatch(path, "boolean", format!("string({s:?})")))
        }
        other => Err(mismatch(path, "boolean", value_type_name(&other))),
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
            push_action(actions, "coerce_string", path, format!("coerced number {s} -> string"));
            Ok(Value::String(s))
        }
        Value::Bool(b) => {
            let s = b.to_string();
            push_action(actions, "coerce_string", path, format!("coerced bool {s} -> string"));
            Ok(Value::String(s))
        }
        other => Err(mismatch(path, "string", value_type_name(&other))),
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

pub fn format_tool_repair_feedback(
    canonical_tool: &str,
    actions: &[ToolRepairAction],
) -> Option<String> {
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
// 2. ToolOutputSpiller & Retention Sweep
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutputResult {
    pub preview: String,
    pub text_for_model: String,
    pub truncated: bool,
    pub original_lines: usize,
    pub original_bytes: usize,
    pub spill_path: Option<PathBuf>,
    pub spill_error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutputSweepReport {
    pub scanned: usize,
    pub removed: usize,
    pub bytes_freed: u64,
}

pub fn truncate_tool_output(text: &str, max_lines: usize, max_bytes: usize) -> (String, bool) {
    let max_lines = max_lines.max(1);
    let max_bytes = max_bytes.max(1);
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= max_lines && text.len() <= max_bytes {
        return (text.to_string(), false);
    }

    let mut out_lines: Vec<&str> = Vec::with_capacity(lines.len().min(max_lines));
    let mut used_bytes = 0usize;
    for line in lines.iter().take(max_lines) {
        let sep_bytes = usize::from(!out_lines.is_empty());
        if used_bytes + sep_bytes + line.len() > max_bytes {
            if out_lines.is_empty() {
                let mut cut = max_bytes.min(line.len());
                while cut > 0 && !line.is_char_boundary(cut) {
                    cut -= 1;
                }
                out_lines.push(&line[..cut]);
            }
            break;
        }
        out_lines.push(line);
        used_bytes += sep_bytes + line.len();
    }
    let mut preview = out_lines.join("\n");
    while preview.ends_with('\n') || preview.ends_with('\r') {
        preview.pop();
    }
    (preview, true)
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

    pub fn spill_dir(&self) -> PathBuf {
        self.data_dir.join(TOOL_OUTPUT_SUBDIR)
    }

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
        let target_path = spill_dir.join(format!("tool_{}.txt", sanitize_tool_id(tool_id)));
        match fs::create_dir_all(&spill_dir)
            .and_then(|_| fs::write(&target_path, raw_output.as_bytes()))
        {
            Ok(()) => ToolOutputResult {
                text_for_model: format!(
                    "{preview}\n\n[Tool output truncated at {} lines / {} bytes; full output ({original_lines} lines, {original_bytes} bytes) spilled to {}]",
                    self.max_lines,
                    self.max_bytes,
                    target_path.display()
                ),
                preview,
                truncated: true,
                original_lines,
                original_bytes,
                spill_path: Some(target_path),
                spill_error: None,
            },
            Err(err) => {
                tracing::warn!(
                    path = %target_path.display(),
                    error = %err,
                    "ToolOutput spill write failed; returning bounded preview only"
                );
                ToolOutputResult {
                    text_for_model: format!(
                        "{preview}\n\n[Tool output truncated at {} lines / {} bytes ({original_lines} lines, {original_bytes} bytes total); disk spill unavailable: {err}]",
                        self.max_lines, self.max_bytes
                    ),
                    preview,
                    truncated: true,
                    original_lines,
                    original_bytes,
                    spill_path: None,
                    spill_error: Some(err.to_string()),
                }
            }
        }
    }
}

pub fn sweep_expired_tool_outputs(
    data_dir: &Path,
    now: SystemTime,
    retention: Duration,
) -> ToolOutputSweepReport {
    let Ok(entries) = fs::read_dir(data_dir.join(TOOL_OUTPUT_SUBDIR)) else {
        return ToolOutputSweepReport::default();
    };
    let mut report = ToolOutputSweepReport::default();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file()
            || !path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.starts_with("tool_"))
        {
            continue;
        }
        report.scanned += 1;
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if now.duration_since(modified).unwrap_or(Duration::ZERO) >= retention
            && fs::remove_file(&path).is_ok()
        {
            report.removed += 1;
            report.bytes_freed += meta.len();
        }
    }
    report
}

// ============================================================================
// 3. Two-Stage Stale Tool-Output Context Pruner (O(M) Incremental Accounting)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrunableMessage {
    pub id: String,
    pub role: String,
    pub tool_name: Option<String>,
    pub content: String,
    pub already_pruned: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPrunerConfig {
    pub compaction_trigger_tokens: usize,
    pub protect_recent_tool_outputs: usize,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPruneReport {
    pub stage1_pruned_count: usize,
    pub bytes_reclaimed: usize,
    pub estimated_tokens_before: usize,
    pub estimated_tokens_after: usize,
    pub needs_full_compaction: bool,
}

#[derive(Debug, Clone)]
pub struct ContextPruner {
    pub config: ContextPrunerConfig,
}

#[inline]
fn estimate_msg_tokens(content_len: usize) -> usize {
    content_len.div_ceil(4).max(1) + 4
}

impl ContextPruner {
    pub fn new(config: ContextPrunerConfig) -> Self {
        Self { config }
    }

    pub fn estimate_tokens(messages: &[PrunableMessage]) -> usize {
        messages
            .iter()
            .map(|m| estimate_msg_tokens(m.content.len()))
            .sum()
    }

    /// Runs Stage 1 stale tool-output pruning in-place in O(M) time using incremental token updates.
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
        let cutoff = tool_indices
            .len()
            .saturating_sub(self.config.protect_recent_tool_outputs);

        let (mut pruned_count, mut bytes_reclaimed, mut current_tokens) =
            (0usize, 0usize, estimated_tokens_before);

        for &idx in tool_indices.iter().take(cutoff) {
            if current_tokens <= self.config.compaction_trigger_tokens {
                break;
            }
            let msg = &mut messages[idx];
            if msg.already_pruned
                || msg.content.len() < self.config.min_prune_bytes
                || !msg.role.eq_ignore_ascii_case("tool")
            {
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
            let new_len = replacement.len();
            msg.content = replacement;
            msg.already_pruned = true;
            pruned_count += 1;
            bytes_reclaimed += old_len - new_len;
            current_tokens = current_tokens
                .saturating_sub(estimate_msg_tokens(old_len))
                .saturating_add(estimate_msg_tokens(new_len));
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
