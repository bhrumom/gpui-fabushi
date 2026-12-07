//! Tolerant JSON extraction and deserialization for LLM-generated editorial feed drafts.
//!
//! Real-world LLM providers frequently wrap JSON payloads in `<think>...</think>` reasoning blocks,
//! markdown ```json fences, leading/trailing prose, single-element JSON arrays, `null` fields,
//! paragraph arrays for `body`, or ISO-8601 date strings for `deadline_at_ms`. This module
//! normalizes those shapes reliably while preserving strict validation of non-empty `title`/`body`.

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::feed::types::{FeedDriverError, FeedPreviewCard, FeedSourceLink};

/// Structured draft decoded from the LLM JSON output prior to link grounding & persistence.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GeneratedPostDraft {
    #[serde(default, deserialize_with = "de_opt_string")]
    pub skip_reason: Option<String>,
    #[serde(default, deserialize_with = "de_string_or_null")]
    pub title: String,
    #[serde(default, deserialize_with = "de_body_string_or_lines")]
    pub body: String,
    #[serde(default, deserialize_with = "de_opt_string")]
    pub icon: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string")]
    pub category: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string")]
    pub why_shown: Option<String>,
    #[serde(default, deserialize_with = "de_vec_or_null")]
    pub source_links: Vec<FeedSourceLink>,
    #[serde(default, deserialize_with = "de_vec_or_null")]
    pub preview_cards: Vec<FeedPreviewCard>,
    #[serde(default, deserialize_with = "de_opt_string")]
    pub action_kind: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string")]
    pub action_label: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string")]
    pub action_prompt: Option<String>,
    #[serde(default, deserialize_with = "de_opt_deadline_ms")]
    pub deadline_at_ms: Option<i64>,
}

/// Parses raw LLM output (including `<think>` blocks, markdown ```json fences, surrounding prose,
/// or single-element arrays) into [`GeneratedPostDraft`].
pub(crate) fn parse_llm_post_payload(raw: &str) -> Result<GeneratedPostDraft, FeedDriverError> {
    let stripped = strip_reasoning_tags(raw);
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return Err(FeedDriverError::Failed(
            "LLM returned empty editorial post payload".to_string(),
        ));
    }

    let mut candidates: Vec<&str> = Vec::new();
    for fence in extract_fenced_blocks(trimmed) {
        let f = fence.trim();
        if !f.is_empty() {
            candidates.push(f);
        }
    }
    for obj in extract_balanced_json_objects(trimmed) {
        candidates.push(obj);
    }
    candidates.push(trimmed);

    let mut last_err: Option<String> = None;
    for cand in candidates {
        if let Ok(val) = serde_json::from_str::<Value>(cand) {
            let target = match val {
                Value::Object(_) => Some(val),
                Value::Array(mut arr) if !arr.is_empty() => {
                    let first = arr.remove(0);
                    first.is_object().then_some(first)
                }
                _ => None,
            };
            if let Some(obj_val) = target {
                match serde_json::from_value::<GeneratedPostDraft>(obj_val) {
                    Ok(draft) => return Ok(draft),
                    Err(e) => last_err = Some(e.to_string()),
                }
            }
        }
    }

    let detail = last_err.unwrap_or_else(|| "no valid JSON object found in response".to_string());
    Err(FeedDriverError::Failed(format!(
        "Failed to parse editorial post JSON: {detail}"
    )))
}

/// Strips `<think>...</think>` and `<reasoning>...</reasoning>` blocks emitted by reasoning models.
fn strip_reasoning_tags(raw: &str) -> String {
    let mut cur = raw.to_string();
    for tag in ["think", "reasoning", "thought"] {
        cur = remove_xml_tag_blocks(&cur, tag);
    }
    cur
}

fn remove_xml_tag_blocks(input: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;
    while idx < input.len() {
        let Some(rel_open) = lower[idx..].find(&open) else {
            out.push_str(&input[idx..]);
            break;
        };
        let open_pos = idx + rel_open;
        let after_tag = open_pos + open.len();
        let valid_boundary = input
            .as_bytes()
            .get(after_tag)
            .is_some_and(|b| matches!(b, b'>' | b' ' | b'\t' | b'\n' | b'\r'));
        if !valid_boundary {
            out.push_str(&input[idx..after_tag]);
            idx = after_tag;
            continue;
        }
        out.push_str(&input[idx..open_pos]);
        if let Some(rel_close) = lower[after_tag..].find(&close) {
            idx = after_tag + rel_close + close.len();
        } else {
            // Unclosed `<think>` tag: skip through the end of the tag header and keep nothing inside.
            break;
        }
    }
    out
}

fn extract_fenced_blocks(input: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel_start) = input[cursor..].find("```") {
        let fence_start = cursor + rel_start + 3;
        let Some(rel_nl) = input[fence_start..].find('\n') else {
            break;
        };
        let body_start = fence_start + rel_nl + 1;
        let Some(rel_end) = input[body_start..].find("```") else {
            blocks.push(&input[body_start..]);
            break;
        };
        let body_end = body_start + rel_end;
        blocks.push(&input[body_start..body_end]);
        cursor = body_end + 3;
    }
    blocks
}

/// Scans `input` for top-level balanced `{ ... }` slices, respecting JSON string escapes.
/// Returned in reverse preference order? No — returns all top-level balanced objects so
/// valid JSON after prose (even if prose has stray `{}`) is still found cleanly.
fn extract_balanced_json_objects(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'{' {
            i += 1;
            continue;
        }
        let start = i;
        let mut depth = 0usize;
        let mut in_str = false;
        let mut escape = false;
        let mut found_end = None;
        let mut j = start;
        while j < bytes.len() {
            let b = bytes[j];
            if in_str {
                if escape {
                    escape = false;
                } else if b == b'\\' {
                    escape = true;
                } else if b == b'"' {
                    in_str = false;
                }
            } else {
                match b {
                    b'"' => in_str = true,
                    b'{' => depth += 1,
                    b'}' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            found_end = Some(j);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            j += 1;
        }
        if let Some(end) = found_end {
            out.push(&input[start..=end]);
            i = end + 1;
        } else {
            break;
        }
    }
    out
}

fn de_string_or_null<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

fn de_opt_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(match val {
        Some(Value::String(s)) => Some(s),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    })
}

fn de_body_string_or_lines<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(match val {
        Some(Value::String(s)) => s,
        Some(Value::Array(items)) => items
            .into_iter()
            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string))
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    })
}

fn de_vec_or_null<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    let Some(Value::Array(items)) = val else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if let Ok(parsed) = serde_json::from_value::<T>(item) {
            out.push(parsed);
        }
    }
    Ok(out)
}

fn de_opt_deadline_ms<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(match val {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .map(normalize_epoch_ms),
        Some(Value::String(s)) => parse_flexible_deadline_str(&s),
        _ => None,
    })
}

fn normalize_epoch_ms(raw: i64) -> i64 {
    // Convert Unix seconds (10-digit) to milliseconds if the model omitted ms.
    if raw > 1_000_000_000 && raw < 100_000_000_000 {
        raw.saturating_mul(1_000)
    } else {
        raw
    }
}

fn parse_flexible_deadline_str(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(n) = s.parse::<i64>() {
        return Some(normalize_epoch_ms(n));
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp_millis());
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M"))
    {
        return Some(Utc.from_utc_datetime(&naive).timestamp_millis());
    }
    if let Ok(date) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        if let Some(naive) = date.and_hms_opt(23, 59, 0) {
            return Some(Utc.from_utc_datetime(&naive).timestamp_millis());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_think_block_containing_braces_and_parses_fenced_json() {
        let raw = r#"<think>Let me organize {draft: 1} carefully before outputting JSON.</think>
Here is the post:
```json
{
  "title": "Rust 异步生态新进展",
  "body": ["Tokio 与 GPUI 协同优化减少了桌面端空闲唤醒。", "建议关注新的定时调度模式。"],
  "icon": "⚡",
  "category": "技术",
  "why_shown": "与你的系统工程关注方向一致。",
  "source_links": [{"title": "Rust Blog", "url": "https://blog.rust-lang.org/"}],
  "preview_cards": null,
  "action_kind": "discuss",
  "action_label": "讨论",
  "deadline_at_ms": "2026-12-15"
}
```"#;
        let draft = parse_llm_post_payload(raw).expect("parse draft");
        assert_eq!(draft.title, "Rust 异步生态新进展");
        assert!(draft.body.contains("Tokio"));
        assert!(draft.body.contains("建议关注"));
        assert_eq!(draft.source_links.len(), 1);
        assert_eq!(draft.source_links[0].label, "Rust Blog");
        assert!(draft.preview_cards.is_empty());
        assert!(draft.deadline_at_ms.is_some());
    }

    #[test]
    fn unwraps_single_element_array_and_handles_nulls() {
        let raw = r#"[{"title": "今日简报", "body": "两条关键动态。", "source_links": null, "deadline_at_ms": null}]"#;
        let draft = parse_llm_post_payload(raw).expect("parse array draft");
        assert_eq!(draft.title, "今日简报");
        assert_eq!(draft.body, "两条关键动态。");
        assert!(draft.source_links.is_empty());
        assert!(draft.deadline_at_ms.is_none());
    }
}
