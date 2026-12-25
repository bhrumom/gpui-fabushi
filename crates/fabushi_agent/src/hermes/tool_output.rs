//! Lossless tool output compaction, spill-to-disk persistence, and direction-aware bounding.
//!
//! Combines OpenBot's compact serialization & actionable truncation design (`model-text-limit.ts`,
//! `cua-driver-structured-text.ts`, `webhook-event-files.ts`, `thread-items.ts`, `mcp-tools.ts`)
//! with lossless workspace artifact spilling so the model never permanently loses data from
//! oversized MCP/connector/terminal/web responses and can always read, search, or aggregate the
//! complete payload within the same turn.

use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Default inline character budget for a single tool output sent into LLM context
/// (matches OpenBot's `MCP_RESULT_TEXT_LIMIT = 40_000`).
pub const DEFAULT_INLINE_TOOL_OUTPUT_CHARS: usize = 40_000;

/// Workspace-relative directory where oversized tool outputs are spilled losslessly.
/// Kept inside `workspace_root` so `read_file`, `search_files`, and `terminal` always pass TIR
/// path validation even when external paths are disallowed.
pub const SPILL_DIR_REL: &str = ".fabushi/tool-outputs";

/// Maximum bytes persisted to disk for a single spilled tool output (16 MiB safety cap).
pub const MAX_SPILL_FILE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum spilled files kept per workspace before oldest files are pruned.
pub const SPILL_MAX_FILES: usize = 64;

/// Maximum age (seconds) for spilled tool-output files before retention cleanup (24 hours).
pub const SPILL_MAX_AGE_SECS: u64 = 24 * 3600;

/// Minimum length for an inline base64-like string before replacing it with a compact placeholder
/// during oversized JSON compaction (matches OpenBot `BINARY_TEXT_MIN_CHARS = 1_024`).
pub const BASE64_COLLAPSE_MIN_CHARS: usize = 1_024;

/// Maximum search window (in chars) when snapping head/tail cut points to a nearby newline.
const LINE_SNAP_WINDOW_CHARS: usize = 400;

/// Direction weighting when an oversized output still exceeds the inline budget after compaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputDirection {
    /// Structured API / MCP / web / file / browser outputs: preserve more opening context (~65%
    /// head + ~30% tail).
    HeadWeighted,
    /// Shell / terminal / build / log outputs: preserve more closing context (~30% head + ~65%
    /// tail) so exit status, test summaries, and error tracebacks stay intact.
    TailWeighted,
}

impl OutputDirection {
    pub fn for_tool(tool_name: &str) -> Self {
        let lower = tool_name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "terminal" | "process_poll" | "process_wait" | "computer_exec" | "execute_code"
        ) || lower.contains("shell")
            || lower.contains("exec")
            || lower.contains("command")
            || lower.ends_with("_logs")
        {
            Self::TailWeighted
        } else {
            Self::HeadWeighted
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutputSpill {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub byte_len: usize,
    pub line_count: usize,
    pub char_count: usize,
    pub is_json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessedToolOutput {
    pub text_for_model: String,
    pub original_chars: usize,
    pub original_lines: usize,
    pub compacted_json: bool,
    pub stripped_fields: usize,
    pub truncated: bool,
    pub spill: Option<ToolOutputSpill>,
}

/// Formats an MCP or native connector `serde_json::Value` into compact model-facing text.
///
/// Mirrors OpenBot's `mcpToolCallResponse`:
/// - Standard MCP `CallToolResult` envelopes (`{ "content": [...] }` or `[{ "type": "text", ... }]`)
///   have their text blocks unwrapped directly instead of being double-JSON-escaped.
/// - Structured JSON values serialize with compact single-line `serde_json::to_string` (never
///   pretty-printed indentation that inflates token/character counts by 2x–3x).
pub fn extract_mcp_display_text(val: &Value) -> String {
    if let Some(obj) = val.as_object() {
        if let Some(structured) = obj.get("structuredContent").filter(|v| !v.is_null()) {
            return serde_json::to_string(structured).unwrap_or_else(|_| structured.to_string());
        }
        if let Some(items) = obj.get("content").and_then(Value::as_array) {
            if let Some(unwrapped) = unwrap_mcp_content_blocks(items) {
                return unwrapped;
            }
        }
    } else if let Some(items) = val.as_array() {
        if let Some(unwrapped) = unwrap_mcp_content_blocks(items) {
            return unwrapped;
        }
    }
    serde_json::to_string(val).unwrap_or_else(|_| val.to_string())
}

fn unwrap_mcp_content_blocks(items: &[Value]) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let looks_like_mcp_blocks = items.iter().all(|item| {
        item.as_object()
            .and_then(|o| o.get("type"))
            .and_then(Value::as_str)
            .is_some_and(|t| matches!(t, "text" | "image" | "audio" | "resource" | "resource_link"))
    });
    if !looks_like_mcp_blocks {
        return None;
    }

    let mut parts: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        match obj.get("type").and_then(Value::as_str).unwrap_or("") {
            "text" => {
                if let Some(text) = obj.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        parts.push(text.to_string());
                    }
                }
            }
            "image" | "audio" => {
                let kind = obj.get("type").and_then(Value::as_str).unwrap_or("binary");
                let mime = obj
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("application/octet-stream");
                let data_len = obj
                    .get("data")
                    .and_then(Value::as_str)
                    .map(str::len)
                    .unwrap_or(0);
                parts.push(format!("[{kind}: {mime}, {data_len} base64 chars]"));
            }
            _ => {
                parts.push(serde_json::to_string(item).unwrap_or_else(|_| item.to_string()));
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// Computes a compact structural summary (top-level type, keys, exact array item counts) so the
/// model always knows exact counts even when a huge JSON response must be truncated.
pub fn summarize_json_structure(val: &Value) -> String {
    match val {
        Value::Array(items) => {
            let mut desc = format!("JSON array ({} items)", items.len());
            if let Some(first_obj) = items.first().and_then(Value::as_object) {
                let keys: Vec<&str> = first_obj.keys().take(8).map(String::as_str).collect();
                if !keys.is_empty() {
                    let suffix = if first_obj.len() > keys.len() {
                        ", …"
                    } else {
                        ""
                    };
                    desc.push_str(&format!("; item keys: [{}{suffix}]", keys.join(", ")));
                }
            }
            desc
        }
        Value::Object(map) => {
            let mut parts: Vec<String> = Vec::new();
            for (k, v) in map.iter().take(10) {
                match v {
                    Value::Array(arr) => parts.push(format!("{k}: [{} items]", arr.len())),
                    Value::Number(n) => parts.push(format!("{k}: {n}")),
                    Value::Bool(b) => parts.push(format!("{k}: {b}")),
                    Value::String(s) if s.chars().count() <= 48 => {
                        parts.push(format!("{k}: {s:?}"))
                    }
                    Value::String(s) => {
                        parts.push(format!("{k}: <string {} chars>", s.chars().count()))
                    }
                    Value::Object(sub) => parts.push(format!("{k}: {{{} keys}}", sub.len())),
                    Value::Null => {}
                }
            }
            if map.len() > 10 {
                parts.push(format!("… +{} keys", map.len() - 10));
            }
            format!("JSON object {{ {} }}", parts.join(", "))
        }
        _ => "JSON value".to_string(),
    }
}

#[derive(Debug, Clone)]
pub struct JsonCompactionResult {
    pub text: String,
    pub stripped_fields: usize,
    pub collapsed_objects: usize,
    pub fits_budget: bool,
}

/// Primary semantic URL fields that must NEVER be stripped during hypermedia noise pruning.
fn is_preserved_url_key(key: &str) -> bool {
    matches!(
        key,
        "url"
            | "html_url"
            | "web_url"
            | "clone_url"
            | "ssh_url"
            | "git_url"
            | "download_url"
            | "permalink"
            | "homepage"
            | "link"
            | "href"
            | "endpoint"
            | "uri"
            | "verification_uri"
            | "redirect_uri"
            | "callback_url"
            | "api_base_url"
            | "base_url"
            | "avatar_url"
            | "image_url"
            | "icon_url"
            | "commit_url"
    )
}

/// Returns `true` for low-value API hypermedia/template keys (e.g. GitHub's 40+ `forks_url`,
/// `keys_url`, `collaborators_url`, `issues_url`, `pulls_url`, `node_id`, `gravatar_id` fields)
/// that bloat raw REST responses by 5x–15x without carrying actionable data.
fn is_hypermedia_noise_key(key: &str, val: &Value) -> bool {
    if is_preserved_url_key(key) {
        return false;
    }
    if matches!(key, "node_id" | "gravatar_id" | "site_admin") {
        return true;
    }
    if key.ends_with("_url")
        || key.ends_with("_urls")
        || key.ends_with("Url")
        || key.ends_with("Urls")
    {
        return matches!(val, Value::String(_) | Value::Null);
    }
    false
}

fn looks_like_base64_blob(s: &str) -> bool {
    if s.len() < BASE64_COLLAPSE_MIN_CHARS {
        return false;
    }
    let body = if let Some(idx) = s.find(";base64,") {
        &s[idx + 8..]
    } else {
        s
    };
    if body.len() < BASE64_COLLAPSE_MIN_CHARS {
        return false;
    }
    // Sample first 512 bytes for base64 alphabet without whitespace prose.
    let sample = &body.as_bytes()[..body.len().min(512)];
    let mut has_space = false;
    for &b in sample {
        if b == b' ' {
            has_space = true;
            break;
        }
        let ok = b.is_ascii_alphanumeric()
            || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_' | b'\n' | b'\r');
        if !ok {
            return false;
        }
    }
    !has_space
}

fn looks_like_bloated_user_object(obj: &Map<String, Value>) -> bool {
    obj.len() >= 5
        && (obj.contains_key("login") || obj.contains_key("username"))
        && (obj.contains_key("avatar_url")
            || obj.contains_key("type")
            || obj.contains_key("followers_url")
            || obj.contains_key("html_url"))
}

fn looks_like_bloated_license_object(obj: &Map<String, Value>) -> bool {
    obj.len() >= 3 && obj.contains_key("spdx_id") && obj.contains_key("key")
}

fn prune_json_value(
    val: &Value,
    aggressive_array_items: bool,
    in_array: bool,
    stripped: &mut usize,
    collapsed: &mut usize,
) -> Value {
    match val {
        Value::String(s) => {
            if looks_like_base64_blob(s) {
                *collapsed += 1;
                Value::String(format!("[{} chars of base64 data]", s.len()))
            } else {
                Value::String(s.clone())
            }
        }
        Value::Array(items) => {
            let next_in_array = true;
            let out: Vec<Value> = items
                .iter()
                .map(|it| {
                    prune_json_value(
                        it,
                        aggressive_array_items,
                        next_in_array,
                        stripped,
                        collapsed,
                    )
                })
                .collect();
            Value::Array(out)
        }
        Value::Object(map) => {
            let has_human_url = map.contains_key("html_url") || map.contains_key("web_url");
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if v.is_null() {
                    *stripped += 1;
                    continue;
                }
                if is_hypermedia_noise_key(k, v) {
                    *stripped += 1;
                    continue;
                }
                if aggressive_array_items && in_array {
                    if matches!(k.as_str(), "avatar_url" | "icon_url") {
                        *stripped += 1;
                        continue;
                    }
                    if has_human_url && matches!(k.as_str(), "url" | "git_url" | "ssh_url") {
                        *stripped += 1;
                        continue;
                    }
                    if matches!(v, Value::String(s) if s.is_empty())
                        || matches!(v, Value::Array(arr) if arr.is_empty())
                    {
                        *stripped += 1;
                        continue;
                    }
                    if let Some(sub) = v.as_object() {
                        if matches!(
                            k.as_str(),
                            "owner"
                                | "user"
                                | "author"
                                | "committer"
                                | "creator"
                                | "assignee"
                                | "organization"
                                | "merged_by"
                        ) && looks_like_bloated_user_object(sub)
                        {
                            let mut compact_user = Map::new();
                            if let Some(login) = sub.get("login").or_else(|| sub.get("username")) {
                                compact_user.insert("login".into(), login.clone());
                            }
                            if let Some(id) = sub.get("id") {
                                compact_user.insert("id".into(), id.clone());
                            }
                            if let Some(ty) = sub.get("type") {
                                compact_user.insert("type".into(), ty.clone());
                            }
                            *collapsed += 1;
                            *stripped += sub.len().saturating_sub(compact_user.len());
                            out.insert(k.clone(), Value::Object(compact_user));
                            continue;
                        }
                        if k == "license" && looks_like_bloated_license_object(sub) {
                            if let Some(spdx) = sub
                                .get("spdx_id")
                                .or_else(|| sub.get("name"))
                                .and_then(Value::as_str)
                            {
                                *collapsed += 1;
                                *stripped += sub.len().saturating_sub(1);
                                out.insert(k.clone(), Value::String(spdx.to_string()));
                                continue;
                            }
                        }
                    }
                }
                out.insert(
                    k.clone(),
                    prune_json_value(v, aggressive_array_items, in_array, stripped, collapsed),
                );
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Compacts an oversized JSON value using two non-destructive passes (the raw payload is spilled
/// separately to disk before calling this):
/// 1. Pass 1 strips `null` fields, redundant REST/GitHub hypermedia `*_url` templates, `node_id`,
///    `gravatar_id`, and collapses `>= 1024`-char base64 blobs, then serializes compactly.
/// 2. Pass 2 (only if Pass 1 still exceeds `max_chars`) also collapses bloated repeated user/owner
///    and license sub-objects inside arrays.
pub fn compact_oversized_json(val: &Value, max_chars: usize) -> JsonCompactionResult {
    let mut stripped1 = 0usize;
    let mut collapsed1 = 0usize;
    let pass1_val = prune_json_value(val, false, false, &mut stripped1, &mut collapsed1);
    let pass1_text = serde_json::to_string(&pass1_val).unwrap_or_else(|_| pass1_val.to_string());
    if pass1_text.chars().count() <= max_chars {
        return JsonCompactionResult {
            text: pass1_text,
            stripped_fields: stripped1,
            collapsed_objects: collapsed1,
            fits_budget: true,
        };
    }

    let mut stripped2 = 0usize;
    let mut collapsed2 = 0usize;
    let pass2_val = prune_json_value(val, true, false, &mut stripped2, &mut collapsed2);
    let pass2_text = serde_json::to_string(&pass2_val).unwrap_or_else(|_| pass2_val.to_string());
    let fits = pass2_text.chars().count() <= max_chars;
    JsonCompactionResult {
        text: pass2_text,
        stripped_fields: stripped2,
        collapsed_objects: collapsed2,
        fits_budget: fits,
    }
}

fn sanitize_filename_segment(raw: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_len));
    for ch in raw.chars() {
        if out.len() >= max_len {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "output".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Persists the complete, untruncated tool output into `<workspace_root>/.fabushi/tool-outputs/`
/// (pretty-printed if valid JSON so line-based `read_file` & `search_files` work cleanly) with
/// `0o600` permissions on Unix and automatic retention pruning.
pub fn spill_tool_output_to_workspace(
    workspace_root: &Path,
    session_id: &str,
    call_seq: usize,
    tool_name: &str,
    raw_text: &str,
    parsed_json: Option<&Value>,
) -> Option<ToolOutputSpill> {
    let spill_dir = workspace_root.join(SPILL_DIR_REL);
    if fs::create_dir_all(&spill_dir).is_err() {
        return None;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&spill_dir, fs::Permissions::from_mode(0o700));
    }

    let (ext, content_to_write, is_json) = match parsed_json {
        Some(val) => {
            let pretty = serde_json::to_string_pretty(val).unwrap_or_else(|_| raw_text.to_string());
            ("json", pretty, true)
        }
        None => ("txt", raw_text.to_string(), false),
    };

    let bytes_to_write = if content_to_write.len() > MAX_SPILL_FILE_BYTES {
        let mut cut = MAX_SPILL_FILE_BYTES;
        while cut > 0 && !content_to_write.is_char_boundary(cut) {
            cut -= 1;
        }
        &content_to_write[..cut]
    } else {
        content_to_write.as_str()
    };

    let sess_slug = sanitize_filename_segment(session_id, 20);
    let tool_slug = sanitize_filename_segment(tool_name, 32);
    let unique_suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let file_name = format!("{sess_slug}_{call_seq:03}_{tool_slug}_{unique_suffix}.{ext}");
    let abs_path = spill_dir.join(&file_name);

    if fs::write(&abs_path, bytes_to_write.as_bytes()).is_err() {
        return None;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&abs_path, fs::Permissions::from_mode(0o600));
    }

    prune_spill_directory(&spill_dir);

    let rel_path = format!("{SPILL_DIR_REL}/{file_name}");
    let line_count = bytes_to_write.lines().count();
    let char_count = bytes_to_write.chars().count();
    let byte_len = bytes_to_write.len();

    Some(ToolOutputSpill {
        rel_path,
        abs_path,
        byte_len,
        line_count,
        char_count,
        is_json,
    })
}

fn prune_spill_directory(spill_dir: &Path) {
    let Ok(entries) = fs::read_dir(spill_dir) else {
        return;
    };
    let now = SystemTime::now();
    let max_age = Duration::from_secs(SPILL_MAX_AGE_SECS);
    let mut kept: Vec<(PathBuf, SystemTime)> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let mtime = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if now.duration_since(mtime).is_ok_and(|age| age > max_age) {
            let _ = fs::remove_file(&path);
        } else {
            kept.push((path, mtime));
        }
    }

    if kept.len() > SPILL_MAX_FILES {
        kept.sort_by_key(|(_, mtime)| *mtime);
        let to_remove = kept.len() - SPILL_MAX_FILES;
        for (path, _) in kept.into_iter().take(to_remove) {
            let _ = fs::remove_file(path);
        }
    }
}

/// Snaps a head cut byte index backward to the nearest newline within `LINE_SNAP_WINDOW_CHARS`
/// so lines are not sliced mid-sentence when newlines exist nearby.
fn snap_head_to_newline(text: &str, head_end_byte: usize) -> usize {
    let head_slice = &text[..head_end_byte];
    let Some(nl_pos) = head_slice.rfind('\n') else {
        return head_end_byte;
    };
    let trailing = &head_slice[nl_pos + 1..];
    if trailing.chars().count() <= LINE_SNAP_WINDOW_CHARS && nl_pos > 0 {
        nl_pos
    } else {
        head_end_byte
    }
}

/// Snaps a tail start byte index forward to the character right after the next newline within
/// `LINE_SNAP_WINDOW_CHARS` (mirrors OpenBot's `scrollbackTail` line alignment).
fn snap_tail_to_newline(text: &str, tail_start_byte: usize) -> usize {
    let tail_slice = &text[tail_start_byte..];
    let Some(rel_nl) = tail_slice.find('\n') else {
        return tail_start_byte;
    };
    let leading = &tail_slice[..rel_nl];
    if leading.chars().count() <= LINE_SNAP_WINDOW_CHARS
        && tail_start_byte + rel_nl + 1 < text.len()
    {
        tail_start_byte + rel_nl + 1
    } else {
        tail_start_byte
    }
}

/// UTF-8 safe, line-boundary-aware head+tail truncation with configurable direction weighting and
/// a caller-supplied middle banner.
pub fn truncate_line_aligned(
    text: &str,
    max_chars: usize,
    direction: OutputDirection,
    build_banner: impl FnOnce(usize, usize, usize, usize) -> String,
) -> String {
    if max_chars < 512 {
        return text.to_string();
    }
    let total_chars = text.chars().count();
    if total_chars <= max_chars {
        return text.to_string();
    }
    let total_lines = text.lines().count();
    let (head_pct, tail_pct) = match direction {
        OutputDirection::HeadWeighted => (62, 30),
        OutputDirection::TailWeighted => (30, 62),
    };
    let head_budget = (max_chars * head_pct) / 100;
    let tail_budget = (max_chars * tail_pct) / 100;

    let raw_head_end = text
        .char_indices()
        .nth(head_budget)
        .map(|(idx, _)| idx)
        .unwrap_or(text.len());
    let tail_start_char = total_chars.saturating_sub(tail_budget);
    let raw_tail_start = text
        .char_indices()
        .nth(tail_start_char)
        .map(|(idx, _)| idx)
        .unwrap_or(text.len());

    let head_end_byte = snap_head_to_newline(text, raw_head_end);
    let tail_start_byte = snap_tail_to_newline(text, raw_tail_start);

    if head_end_byte >= tail_start_byte {
        return text.to_string();
    }

    let head = &text[..head_end_byte];
    let omitted = &text[head_end_byte..tail_start_byte];
    let tail = &text[tail_start_byte..];
    let omitted_chars = omitted.chars().count();
    let omitted_lines = omitted.lines().count();
    let banner = build_banner(omitted_chars, omitted_lines, total_chars, total_lines);

    format!("{head}\n\n{banner}\n\n{tail}")
}

/// Splits an optional leading `[Security notice: ...]\n` header added by `SecurityEngine` so JSON
/// compaction and pretty spilling still see the underlying payload cleanly.
fn split_security_prefix(text: &str) -> (&str, &str) {
    if text.starts_with("[Security notice:") {
        if let Some(nl) = text.find('\n') {
            return (&text[..=nl], &text[nl + 1..]);
        }
    }
    ("", text)
}

/// Runs the complete 4-stage tool output pipeline:
/// 0. Fast-path passthrough when `raw_output <= max_inline_chars`.
/// 1. Lossless spill-to-disk into `<workspace_root>/.fabushi/tool-outputs/` (pretty-printed JSON
///    when valid JSON, `0o600` perms, automatic retention pruning).
/// 2. Smart lossless-backed JSON compaction (strips `null`s, redundant REST hypermedia `*_url`
///    templates, base64 blobs, and bloated repeated user/license objects inside arrays) — if the
///    compacted JSON fits within budget, ALL items are delivered intact with ZERO truncation!
/// 3. Direction-aware, line-boundary-aligned head+tail truncation with exact JSON structure/counts,
///    exact saved file path, and concrete `read_file`/`search_files`/`jq`/pagination recovery steps.
pub fn process_tool_output_for_model(
    workspace_root: Option<&Path>,
    session_id: &str,
    call_seq: usize,
    tool_name: &str,
    raw_output: &str,
    max_inline_chars: usize,
) -> ProcessedToolOutput {
    let original_chars = raw_output.chars().count();
    let original_lines = raw_output.lines().count();

    if max_inline_chars < 512 || original_chars <= max_inline_chars {
        return ProcessedToolOutput {
            text_for_model: raw_output.to_string(),
            original_chars,
            original_lines,
            compacted_json: false,
            stripped_fields: 0,
            truncated: false,
            spill: None,
        };
    }

    let (sec_prefix, payload) = split_security_prefix(raw_output);
    let trimmed_payload = payload.trim();
    let parsed_json: Option<Value> =
        if trimmed_payload.starts_with('{') || trimmed_payload.starts_with('[') {
            serde_json::from_str::<Value>(trimmed_payload).ok()
        } else {
            None
        };

    // Stage 1: Persist the 100% untruncated output to workspace before any compaction/truncation.
    let spill = workspace_root.and_then(|ws| {
        spill_tool_output_to_workspace(
            ws,
            session_id,
            call_seq,
            tool_name,
            payload,
            parsed_json.as_ref(),
        )
    });

    // Stage 2: If JSON, attempt smart compaction so verbose REST/MCP payloads fit completely
    // without losing a single item!
    let json_summary = parsed_json.as_ref().map(summarize_json_structure);
    let mut candidate_text = payload.to_string();
    let mut compacted_json = false;
    let mut stripped_fields = 0usize;

    if let Some(ref val) = parsed_json {
        // Reserve ~420 chars for the prefix + concise compaction note.
        let note_reserve = sec_prefix.chars().count() + 420;
        let compact_budget = max_inline_chars.saturating_sub(note_reserve).max(512);
        let compact = compact_oversized_json(val, compact_budget);
        stripped_fields = compact.stripped_fields;
        if compact.fits_budget {
            let mut note = format!(
                "[Compacted JSON output: {original_chars} -> {} chars",
                compact.text.chars().count()
            );
            if compact.stripped_fields > 0 || compact.collapsed_objects > 0 {
                note.push_str(&format!(
                    ", stripped {} null/hypermedia fields",
                    compact.stripped_fields
                ));
                if compact.collapsed_objects > 0 {
                    note.push_str(&format!(
                        ", collapsed {} repeated sub-objects",
                        compact.collapsed_objects
                    ));
                }
            }
            if let Some(ref summary) = json_summary {
                note.push_str(&format!("; {summary} — all items preserved"));
            }
            if let Some(ref sp) = spill {
                note.push_str(&format!(
                    ". Full raw JSON ({} lines) saved to: {}",
                    sp.line_count, sp.rel_path
                ));
            }
            note.push(']');

            return ProcessedToolOutput {
                text_for_model: format!("{sec_prefix}{}\n{note}", compact.text),
                original_chars,
                original_lines,
                compacted_json: true,
                stripped_fields,
                truncated: false,
                spill,
            };
        }
        // Even if it still needs truncation, prefer the compacted text when it significantly
        // increases how many real records fit in the inline preview.
        if compact.text.chars().count() < payload.chars().count() {
            candidate_text = compact.text;
            compacted_json = true;
        }
    }

    // Stage 3: Direction-aware, line-aligned truncation with truthful spill & recovery guidance.
    let direction = OutputDirection::for_tool(tool_name);
    let effective_budget = max_inline_chars
        .saturating_sub(sec_prefix.chars().count())
        .max(512);

    let spill_ref = spill.as_ref();
    let summary_ref = json_summary.as_deref();
    let is_connector_or_mcp = tool_name.starts_with("github_")
        || tool_name.starts_with("slack_")
        || tool_name.starts_with("discord_")
        || tool_name.starts_with("telegram_")
        || tool_name.starts_with("mcp_")
        || parsed_json.is_some();

    let truncated_body = truncate_line_aligned(
        &candidate_text,
        effective_budget,
        direction,
        |omitted_chars, omitted_lines, shown_total_chars, shown_total_lines| {
            let mut lines = Vec::new();
            lines.push(format!(
                "[... output truncated: {omitted_chars} chars (~{omitted_lines} lines) omitted from {shown_total_chars} chars ({shown_total_lines} lines; raw output was {original_chars} chars, {original_lines} lines)."
            ));
            if let Some(summary) = summary_ref {
                lines.push(format!("Structure: {summary}"));
            }
            if let Some(sp) = spill_ref {
                lines.push(format!(
                    "Full untruncated output saved to: {} ({} chars, {} lines, {} bytes).",
                    sp.rel_path, sp.char_count, sp.line_count, sp.byte_len
                ));
                lines.push(
                    "To inspect or count the full data accurately (never guess omitted items):"
                        .to_string(),
                );
                lines.push(format!(
                    "- Slice lines: read_file(path=\"{}\", start_line=1, limit=200)",
                    sp.rel_path
                ));
                lines.push(format!(
                    "- Search: search_files(path=\"{}\", query=\"<keyword>\")",
                    sp.rel_path
                ));
                if sp.is_json {
                    lines.push(format!(
                        "- Aggregate/filter JSON: terminal(command=\"jq 'keys // length' {}\") or python3",
                        sp.rel_path
                    ));
                }
            }
            if is_connector_or_mcp {
                lines.push(
                    "- Or call this tool again with pagination/filter arguments (such as page, per_page, query, or compact=true)."
                        .to_string(),
                );
            }
            let last = lines.pop().unwrap_or_default();
            lines.push(format!("{last} ...]"));
            lines.join("\n")
        },
    );

    ProcessedToolOutput {
        text_for_model: format!("{sec_prefix}{truncated_body}"),
        original_chars,
        original_lines,
        compacted_json,
        stripped_fields,
        truncated: true,
        spill,
    }
}
