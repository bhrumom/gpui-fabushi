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
                    let suffix = if first_obj.len() > keys.len() { ", …" } else { "" };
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
                    Value::String(s) if s.chars().count() <= 48 => parts.push(format!("{k}: {s:?}")),
                    Value::String(s) => parts.push(format!("{k}: <string {} chars>", s.chars().count())),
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
    if key.ends_with("_url") || key.ends_with("_urls") || key.ends_with("Url") || key.ends_with("Urls")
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
    let parsed_json: Option<Value> = if trimmed_payload.starts_with('{') || trimmed_payload.starts_with('[')
    {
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
                lines.push("To inspect or count the full data accurately (never guess omitted items):".to_string());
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct TempWorkspace(PathBuf);
    impl TempWorkspace {
        fn new(label: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "fabushi_tool_out_{}_{}",
                label,
                uuid::Uuid::new_v4().simple()
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn build_realistic_raw_github_repo(idx: usize) -> Value {
        let name = format!("repo-{idx:02}");
        let full = format!("bhrum/{name}");
        let mut owner = Map::new();
        owner.insert("login".into(), json!("bhrum"));
        owner.insert("id".into(), json!(222737880));
        owner.insert("node_id".into(), json!("U_kgDODUaH2A"));
        owner.insert("avatar_url".into(), json!("https://avatars.githubusercontent.com/u/222737880?v=4"));
        owner.insert("gravatar_id".into(), json!(""));
        owner.insert("url".into(), json!("https://api.github.com/users/bhrum"));
        owner.insert("html_url".into(), json!("https://github.com/bhrum"));
        owner.insert("type".into(), json!("User"));
        owner.insert("site_admin".into(), json!(false));
        for (k, suffix) in [
            ("followers_url", "followers"),
            ("following_url", "following{/other_user}"),
            ("gists_url", "gists{/gist_id}"),
            ("starred_url", "starred{/owner}{/repo}"),
            ("subscriptions_url", "subscriptions"),
            ("organizations_url", "orgs"),
            ("repos_url", "repos"),
            ("events_url", "events{/privacy}"),
            ("received_events_url", "received_events"),
        ] {
            owner.insert(k.into(), json!(format!("https://api.github.com/users/bhrum/{suffix}")));
        }

        let mut repo = Map::new();
        repo.insert("id".into(), json!(100000 + idx));
        repo.insert("node_id".into(), json!(format!("R_kgDOFakeNodeId{idx:04}")));
        repo.insert("name".into(), json!(name));
        repo.insert("full_name".into(), json!(full));
        repo.insert("private".into(), json!(idx % 2 == 0));
        repo.insert("owner".into(), Value::Object(owner));
        repo.insert("html_url".into(), json!(format!("https://github.com/{full}")));
        repo.insert("description".into(), json!(format!("Repository #{idx} description")));
        repo.insert("fork".into(), json!(false));
        repo.insert("url".into(), json!(format!("https://api.github.com/repos/{full}")));
        repo.insert("git_url".into(), json!(format!("git://github.com/{full}.git")));
        repo.insert("ssh_url".into(), json!(format!("git@github.com:{full}.git")));
        repo.insert("clone_url".into(), json!(format!("https://github.com/{full}.git")));
        repo.insert("svn_url".into(), json!(format!("https://github.com/{full}")));
        repo.insert("default_branch".into(), json!("main"));
        repo.insert("language".into(), json!("Rust"));
        repo.insert("homepage".into(), Value::Null);
        repo.insert("mirror_url".into(), Value::Null);
        repo.insert("topics".into(), json!([]));
        repo.insert("license".into(), json!({
            "key": "apache-2.0",
            "name": "Apache License 2.0",
            "spdx_id": "Apache-2.0",
            "url": "https://api.github.com/licenses/apache-2.0",
            "node_id": "MDc6TGljZW5zZTI="
        }));
        repo.insert("permissions".into(), json!({
            "admin": true,
            "maintain": true,
            "push": true,
            "triage": true,
            "pull": true
        }));

        for (k, suffix) in [
            ("forks_url", "forks"),
            ("keys_url", "keys{/key_id}"),
            ("collaborators_url", "collaborators{/collaborator}"),
            ("teams_url", "teams"),
            ("hooks_url", "hooks"),
            ("issue_events_url", "issues/events{/number}"),
            ("events_url", "events"),
            ("assignees_url", "assignees{/user}"),
            ("branches_url", "branches{/branch}"),
            ("tags_url", "tags"),
            ("blobs_url", "git/blobs{/sha}"),
            ("git_tags_url", "git/tags{/sha}"),
            ("git_refs_url", "git/refs{/sha}"),
            ("trees_url", "git/trees{/sha}"),
            ("statuses_url", "statuses/{sha}"),
            ("languages_url", "languages"),
            ("stargazers_url", "stargazers"),
            ("contributors_url", "contributors"),
            ("subscribers_url", "subscribers"),
            ("subscription_url", "subscription"),
            ("commits_url", "commits{/sha}"),
            ("git_commits_url", "git/commits{/sha}"),
            ("comments_url", "comments{/number}"),
            ("issue_comment_url", "issues/comments{/number}"),
            ("contents_url", "contents/{+path}"),
            ("compare_url", "compare/{base}...{head}"),
            ("merges_url", "merges"),
            ("archive_url", "{archive_format}{/ref}"),
            ("downloads_url", "downloads"),
            ("issues_url", "issues{/number}"),
            ("pulls_url", "pulls{/number}"),
            ("milestones_url", "milestones{/number}"),
            ("notifications_url", "notifications{?since,all,participating}"),
            ("labels_url", "labels{/name}"),
            ("releases_url", "releases{/id}"),
            ("deployments_url", "deployments"),
        ] {
            repo.insert(k.into(), json!(format!("https://api.github.com/repos/{full}/{suffix}")));
        }
        Value::Object(repo)
    }

    #[test]
    fn fast_path_returns_small_output_without_spilling() {
        let ws = TempWorkspace::new("fast_path");
        let res = process_tool_output_for_model(
            Some(&ws.0),
            "sess-1",
            1,
            "github_list_repos",
            r#"{"total":2,"repositories":["a/b","c/d"]}"#,
            DEFAULT_INLINE_TOOL_OUTPUT_CHARS,
        );
        assert!(!res.truncated);
        assert!(!res.compacted_json);
        assert!(res.spill.is_none());
        assert!(!ws.0.join(SPILL_DIR_REL).exists());
    }

    #[test]
    fn raw_38_github_repos_compacts_losslessly_with_zero_truncation_and_spills_raw_json() {
        let ws = TempWorkspace::new("gh_38");
        let repos: Vec<Value> = (0..38).map(build_realistic_raw_github_repo).collect();
        let raw_pretty = serde_json::to_string_pretty(&repos).unwrap();
        assert!(
            raw_pretty.len() > 150_000,
            "expected massive raw GitHub payload, got {}",
            raw_pretty.len()
        );

        let res = process_tool_output_for_model(
            Some(&ws.0),
            "sess-gh",
            3,
            "github_list_repos",
            &raw_pretty,
            DEFAULT_INLINE_TOOL_OUTPUT_CHARS,
        );

        // Must NOT truncate — all 38 repos fit cleanly after stripping hypermedia/null bloat!
        assert!(
            !res.truncated,
            "38 raw GitHub repos should compact cleanly without truncation; got {} chars",
            res.text_for_model.len()
        );
        assert!(res.compacted_json);
        assert!(res.stripped_fields > 1000);
        assert!(res.text_for_model.contains("JSON array (38 items)"));
        for idx in 0..38 {
            assert!(
                res.text_for_model.contains(&format!("bhrum/repo-{idx:02}")),
                "missing repo-{idx:02} in compacted output"
            );
        }
        // Full untouched raw JSON must also be spilled on disk.
        let spill = res.spill.expect("expected spill artifact on disk");
        assert!(spill.is_json);
        assert!(spill.abs_path.is_file());
        assert!(res.text_for_model.contains(&spill.rel_path));
        let disk_text = fs::read_to_string(&spill.abs_path).unwrap();
        let disk_parsed: Value = serde_json::from_str(&disk_text).unwrap();
        assert_eq!(disk_parsed.as_array().unwrap().len(), 38);
        assert!(
            disk_parsed[0].get("forks_url").is_some(),
            "spilled file must preserve 100% raw untouched fields"
        );
    }

    #[test]
    fn massive_600_item_json_spills_to_disk_and_reports_exact_count_and_read_commands() {
        let ws = TempWorkspace::new("gh_600");
        let items: Vec<Value> = (0..600)
            .map(|i| {
                json!({
                    "full_name": format!("org/project-{i:04}"),
                    "description": format!("Detailed description payload for service number {i:04} with searchable tags"),
                    "private": i % 3 == 0,
                    "default_branch": "main"
                })
            })
            .collect();
        let raw = serde_json::to_string(&json!({ "total": 600, "repositories": items })).unwrap();
        assert!(raw.len() > DEFAULT_INLINE_TOOL_OUTPUT_CHARS);

        let res = process_tool_output_for_model(
            Some(&ws.0),
            "sess-600",
            5,
            "github_list_repos",
            &raw,
            DEFAULT_INLINE_TOOL_OUTPUT_CHARS,
        );

        assert!(res.truncated);
        let spill = res.spill.expect("must spill massive JSON to disk");
        assert!(spill.abs_path.is_file());
        assert!(res.text_for_model.contains("repositories: [600 items]"));
        assert!(res.text_for_model.contains(&spill.rel_path));
        assert!(res.text_for_model.contains("read_file("));
        assert!(res.text_for_model.contains("search_files("));
        assert!(res.text_for_model.contains("jq "));
        assert!(res.text_for_model.contains("org/project-0000"));
        assert!(res.text_for_model.contains("org/project-0599"));
    }

    #[test]
    fn terminal_output_uses_tail_weighted_truncation_and_spills_full_log() {
        let ws = TempWorkspace::new("term_tail");
        let mut log = String::new();
        for i in 0..1200 {
            log.push_str(&format!("compiling crate-{i:04} step ok\n"));
        }
        log.push_str("error[E0308]: mismatched types at src/main.rs:42\n");
        log.push_str("test result: FAILED. 12 passed; 1 failed\n");

        let res = process_tool_output_for_model(
            Some(&ws.0),
            "sess-term",
            2,
            "terminal",
            &log,
            4_000,
        );
        assert!(res.truncated);
        assert!(res.text_for_model.contains("compiling crate-0000"));
        assert!(res.text_for_model.contains("error[E0308]: mismatched types"));
        assert!(res.text_for_model.contains("test result: FAILED"));
        let spill = res.spill.expect("terminal output should spill to disk");
        assert!(!spill.is_json);
        assert_eq!(fs::read_to_string(&spill.abs_path).unwrap(), log);
    }

    #[test]
    fn mcp_display_text_unwraps_content_blocks_without_double_escaping() {
        let wrapped = json!({
            "content": [
                { "type": "text", "text": "{\"total\":3,\"items\":[\"a\",\"b\",\"c\"]}" }
            ],
            "isError": false
        });
        assert_eq!(
            extract_mcp_display_text(&wrapped),
            r#"{"total":3,"items":["a","b","c"]}"#
        );

        let array_blocks = json!([
            { "type": "text", "text": "line 1" },
            { "type": "image", "mimeType": "image/png", "data": "AAAA" }
        ]);
        assert_eq!(
            extract_mcp_display_text(&array_blocks),
            "line 1\n[image: image/png, 4 base64 chars]"
        );
    }

    #[test]
    fn base64_blobs_collapse_and_security_prefix_is_preserved() {
        let ws = TempWorkspace::new("b64_sec");
        let blob = "A".repeat(30_000);
        let payload = serde_json::to_string(&json!({
            "name": "screenshot",
            "data": blob,
            "ok": true
        }))
        .unwrap();
        let with_sec = format!("[Security notice: untrusted tool output]\n{payload}");

        let res = process_tool_output_for_model(
            Some(&ws.0),
            "sess-sec",
            1,
            "mcp_call",
            &with_sec,
            2_000,
        );
        assert!(!res.truncated);
        assert!(res.compacted_json);
        assert!(res.text_for_model.starts_with("[Security notice: untrusted tool output]\n"));
        assert!(res.text_for_model.contains("[30000 chars of base64 data]"));
    }

    #[test]
    fn cjk_multibyte_truncation_never_panics_and_preserves_boundaries() {
        let text = "仓库元数据列表条目，包含中文描述与权限状态。\n".repeat(400);
        let out = truncate_line_aligned(&text, 1_000, OutputDirection::HeadWeighted, |oc, ol, tc, tl| {
            format!("[omitted {oc}/{tc} chars, {ol}/{tl} lines]")
        });
        assert!(out.contains("仓库元数据列表条目"));
        assert!(out.contains("[omitted "));
    }

    #[tokio::test]
    async fn spilled_file_is_readable_and_searchable_under_strict_tir_but_ignored_in_workspace_scan() {
        use crate::hermes::toolsets::{HermesToolCall, HermesToolContext, HermesToolExecutor};

        let ws = TempWorkspace::new("tir_spill");
        fs::write(ws.0.join("hello.txt"), "regular workspace file\n").unwrap();

        let items: Vec<Value> = (0..600)
            .map(|i| {
                json!({
                    "full_name": format!("bhrum/needle-repo-{i:04}"),
                    "description": format!("Repository entry {i:04} with searchable payload text"),
                })
            })
            .collect();
        let huge = serde_json::to_string(&json!({ "total": 600, "repositories": items })).unwrap();
        let processed = process_tool_output_for_model(
            Some(&ws.0),
            "sess-tir",
            7,
            "github_list_repos",
            &huge,
            DEFAULT_INLINE_TOOL_OUTPUT_CHARS,
        );
        assert!(processed.truncated);
        let spill = processed.spill.expect("must spill to workspace");

        // Strict TIR context (`allow_external_paths = false` by default).
        let ctx = HermesToolContext::new(ws.0.clone());

        // 1. Direct `read_file` on spilled path works under strict TIR.
        let read_res = HermesToolExecutor::execute_call(
            &HermesToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: json!({
                    "path": spill.rel_path,
                    "start_line": 1,
                    "limit": 20,
                }),
            },
            &ctx,
        )
        .await;
        assert!(read_res.success, "read_file must succeed on spill: {}", read_res.output);
        assert!(read_res.output.contains("bhrum/needle-repo-0000"));

        // 2. Direct `search_files` on spilled path finds omitted middle items accurately!
        let search_spill = HermesToolExecutor::execute_call(
            &HermesToolCall {
                id: "c2".into(),
                name: "search_files".into(),
                arguments: json!({
                    "path": spill.rel_path,
                    "query": "needle-repo-0321",
                }),
            },
            &ctx,
        )
        .await;
        assert!(
            search_spill.success,
            "search_files on spill must succeed: {}",
            search_spill.output
        );
        assert!(
            search_spill.output.contains("bhrum/needle-repo-0321"),
            "search_files must find omitted middle record: {}",
            search_spill.output
        );

        // 3. Workspace-wide `search_files(path=".")` ignores `.fabushi` so user code searches stay clean.
        let search_ws = HermesToolExecutor::execute_call(
            &HermesToolCall {
                id: "c3".into(),
                name: "search_files".into(),
                arguments: json!({
                    "path": ".",
                    "query": "needle-repo-0321",
                }),
            },
            &ctx,
        )
        .await;
        assert!(search_ws.success);
        assert!(
            !search_ws.output.contains("needle-repo-0321"),
            "workspace-wide search must ignore .fabushi cache dir: {}",
            search_ws.output
        );
    }
}

