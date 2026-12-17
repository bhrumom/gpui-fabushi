//! Layer-1 fail-closed host file resolution, secret-path filtering, and bounded
//! wire-safe attachment staging for universal Mini-App WebMCP file sending.

use std::fs::File;
use std::io::Read;
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64_STD;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::file_attachment_policy::{
    cap_utf8_bytes, extract_bounded_utf8_preview, is_text_like_file, resolve_mime_type,
    sanitize_webmcp_filename, validate_and_canonicalize_host_file,
};
pub use super::file_lease::{
    DEFAULT_HEADLESS_MAX_FILE_BYTES, HOST_FILE_LEASE_TTL_SECS, HostFileLeaseRegistry,
    MAX_ACTIVE_HOST_FILE_LEASES, StagedHostFile, StagedWebMcpFileArgs,
    UNLIMITED_WEBMCP_FILE_BYTES, WEBMCP_HOST_FILE_LEASES_ARG_KEY,
    global_host_file_lease_registry,
};

/// Reserved argument key populated exclusively by the trusted host after file resolution.
pub const WEBMCP_FILES_ARG_KEY: &str = "_fabushi_files";
/// Default max inline byte budget for local desktop WebView delivery (4 MiB).
pub const DEFAULT_LOCAL_MAX_INLINE_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Default max inline byte budget for remote WS / HTTP `server_action` delivery (1 MiB).
pub const DEFAULT_REMOTE_MAX_INLINE_FILE_BYTES: usize = 1024 * 1024;
/// Max UTF-8 preview size attached for text-like files (64 KiB, matching Mini-App UI).
pub const MAX_TEXT_PREVIEW_BYTES: usize = 64 * 1024;

const STREAM_CHUNK_BYTES: usize = 256 * 1024;

/// Wire-safe file attachment resolved by the host and injected into `_fabushi_files`.
///
/// Raw host filesystem paths are intentionally omitted so untrusted Mini-App JS or
/// remote `server_action` endpoints never learn host directory structure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebMcpFileAttachment {
    pub file_name: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub encoding: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_preview: Option<String>,
    pub inline_content_available: bool,
}

/// Host-enforced path, secret-denylist, and size policy for WebMCP file resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebMcpFileResolutionPolicy {
    pub workspace_root: PathBuf,
    pub allow_external_paths: bool,
    pub denied_paths: Vec<PathBuf>,
    pub max_inline_bytes: usize,
    pub max_file_bytes: u64,
    pub max_files: usize,
}

impl Default for WebMcpFileResolutionPolicy {
    fn default() -> Self {
        Self::for_workspace(PathBuf::from("."))
    }
}

impl WebMcpFileResolutionPolicy {
    pub fn for_workspace(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            allow_external_paths: false,
            denied_paths: Vec::new(),
            max_inline_bytes: DEFAULT_LOCAL_MAX_INLINE_FILE_BYTES,
            max_file_bytes: browser_policy::MAX_UPLOAD_FILE_BYTES,
            max_files: browser_policy::MAX_UPLOAD_FILES_PER_CALL,
        }
    }
}

/// Output of [`resolve_webmcp_file_arguments`].
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedWebMcpFileArgs {
    pub sanitized_args: Value,
    pub attachments: Vec<WebMcpFileAttachment>,
    pub had_host_file_path: bool,
}

/// Returns `true` when `args` contains at least one host-resolved `_fabushi_files` attachment.
pub fn has_resolved_webmcp_files(args: &Value) -> bool {
    args.get(WEBMCP_FILES_ARG_KEY)
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty())
}

/// Returns `true` when raw (pre-resolution) tool arguments reference any host file path field.
pub(crate) fn has_host_file_path_arg(args: &Value) -> bool {
    let Some(obj) = args.as_object() else {
        return false;
    };
    for key in ["file_path", "filePath"] {
        if obj
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
    }
    if let Some(file_obj) = obj.get("file").and_then(Value::as_object) {
        for key in ["path", "file_path", "filePath"] {
            if file_obj
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            {
                return true;
            }
        }
    }
    if let Some(arr) = obj.get("files").and_then(Value::as_array) {
        for item in arr {
            if item.as_str().is_some_and(|s| !s.trim().is_empty()) {
                return true;
            }
            if let Some(item_obj) = item.as_object() {
                for key in ["path", "file_path", "filePath"] {
                    if item_obj
                        .get(key)
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Resolves local host file paths and inline file payloads (`file_text`/`file_base64`) into
/// normalized, bounded [`WebMcpFileAttachment`] entries under `_fabushi_files`.
///
/// Security invariants:
/// - Always strips any LLM-supplied `_fabushi_files` and `_fabushi_host_file_leases` first.
/// - Fails closed on UNC/device/autofs paths, symlinks, non-regular files, workspace escapes,
///   explicit `denied_paths`, OS credential paths, and unconditional secret-file denylist items.
/// - Strips all raw host paths (`file_path`, `filePath`, `files[].path`, etc.) from outgoing args.
pub fn resolve_webmcp_file_arguments(
    args: &Value,
    policy: &WebMcpFileResolutionPolicy,
) -> Result<ResolvedWebMcpFileArgs, String> {
    let staged = resolve_webmcp_file_arguments_staged(args, policy)?;
    Ok(ResolvedWebMcpFileArgs {
        sanitized_args: staged.sanitized_args,
        attachments: staged.attachments,
        had_host_file_path: staged.had_host_file_path,
    })
}

/// Zero-TOCTOU variant of [`resolve_webmcp_file_arguments`] that retains already-opened
/// [`StagedHostFile`] handles for zero-copy streaming into headless `.fapp` WASM instances.
pub fn resolve_webmcp_file_arguments_staged(
    args: &Value,
    policy: &WebMcpFileResolutionPolicy,
) -> Result<StagedWebMcpFileArgs, String> {
    let mut sanitized = args.clone();
    let Some(map) = sanitized.as_object_mut() else {
        return Ok(StagedWebMcpFileArgs {
            sanitized_args: sanitized,
            attachments: Vec::new(),
            had_host_file_path: false,
            staged_files: Vec::new(),
        });
    };

    // Never accept forged host-resolved attachments or host file leases from untrusted input.
    map.remove(WEBMCP_FILES_ARG_KEY);
    map.remove(WEBMCP_HOST_FILE_LEASES_ARG_KEY);

    let max_files = policy.max_files.max(1);
    let mut staged_files: Vec<StagedHostFile> = Vec::new();
    let mut had_host_file_path = false;

    let top_file_path = take_optional_path_field(map, "file_path")?
        .or(take_optional_path_field(map, "filePath")?);
    let top_name_override = peek_non_empty_str(map, &["file_name", "fileName"]);
    let top_mime_override =
        peek_non_empty_str(map, &["file_mime_type", "fileMimeType", "mime_type", "mimeType"]);
    let top_inline_text = take_optional_string_field(map, "file_text")?
        .or(take_optional_string_field(map, "fileText")?);
    let top_inline_b64 = take_optional_string_field(map, "file_base64")?
        .or(take_optional_string_field(map, "fileBase64")?);

    if let Some(raw_path) = top_file_path {
        ensure_file_count_budget(staged_files.len() + 1, max_files)?;
        let staged = resolve_host_file_to_staged(
            &raw_path,
            top_name_override.as_deref(),
            top_mime_override.as_deref(),
            policy,
        )?;
        had_host_file_path = true;
        staged_files.push(staged);
    } else if top_inline_b64.is_some() || top_inline_text.is_some() {
        ensure_file_count_budget(staged_files.len() + 1, max_files)?;
        let staged = build_inline_staged(
            top_name_override.as_deref(),
            top_mime_override.as_deref(),
            top_inline_b64.as_deref(),
            top_inline_text.as_deref(),
            policy,
        )?;
        staged_files.push(staged);
    }

    if let Some(file_val) = map.remove("file") {
        if !file_val.is_null() {
            ensure_file_count_budget(staged_files.len() + 1, max_files)?;
            let (staged, is_host) = resolve_file_spec_value(&file_val, "file", policy)?;
            had_host_file_path |= is_host;
            staged_files.push(staged);
        }
    }

    if let Some(files_val) = map.remove("files") {
        if !files_val.is_null() {
            let arr = files_val
                .as_array()
                .ok_or_else(|| "WebMCP 'files' argument must be an array".to_string())?;
            ensure_file_count_budget(staged_files.len().saturating_add(arr.len()), max_files)?;
            for (idx, item) in arr.iter().enumerate() {
                let (staged, is_host) =
                    resolve_file_spec_value(item, &format!("files[{idx}]"), policy)?;
                had_host_file_path |= is_host;
                staged_files.push(staged);
            }
        }
    }

    let attachments: Vec<WebMcpFileAttachment> = staged_files
        .iter()
        .map(|s| s.attachment.clone())
        .collect();

    if !attachments.is_empty() {
        if let Some(first) = attachments.first() {
            if map.contains_key("file_name") {
                map.insert("file_name".to_string(), Value::String(first.file_name.clone()));
            }
            if map.contains_key("fileName") {
                map.insert("fileName".to_string(), Value::String(first.file_name.clone()));
            }
        }
        let encoded = serde_json::to_value(&attachments)
            .map_err(|e| format!("Failed serializing resolved WebMCP files: {e}"))?;
        map.insert(WEBMCP_FILES_ARG_KEY.to_string(), encoded);
    }

    Ok(StagedWebMcpFileArgs {
        sanitized_args: sanitized,
        attachments,
        had_host_file_path,
        staged_files,
    })
}

/// Downgrades any `_fabushi_files` entry whose byte payload exceeds `max_inline_bytes` to
/// metadata-only (`content_base64` removed, `encoding = "metadata_only"`,
/// `inline_content_available = false`), preserving verified `file_name`, `mime_type`,
/// `size_bytes`, `sha256`, and bounded `text_preview`.
pub fn strip_oversized_inline_content(args: &Value, max_inline_bytes: usize) -> Value {
    let mut out = args.clone();
    let Some(arr) = out
        .as_object_mut()
        .and_then(|m| m.get_mut(WEBMCP_FILES_ARG_KEY))
        .and_then(Value::as_array_mut)
    else {
        return out;
    };

    for item in arr.iter_mut() {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        let declared_size = obj.get("size_bytes").and_then(Value::as_u64).unwrap_or(0);
        let b64_oversized = obj
            .get("content_base64")
            .and_then(Value::as_str)
            .is_some_and(|b64| estimated_decoded_base64_len(b64) > max_inline_bytes);
        if declared_size > max_inline_bytes as u64 || b64_oversized {
            obj.remove("content_base64");
            let has_host_transport = obj
                .get("host_staged_available")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || obj
                    .get("native_chooser_armed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            if !has_host_transport {
                obj.insert(
                    "encoding".to_string(),
                    Value::String("metadata_only".to_string()),
                );
            }
            obj.insert("inline_content_available".to_string(), Value::Bool(false));
        }
        if let Some(preview) = obj.get("text_preview").and_then(Value::as_str) {
            if preview.len() > MAX_TEXT_PREVIEW_BYTES {
                let capped = cap_utf8_bytes(preview, MAX_TEXT_PREVIEW_BYTES);
                obj.insert("text_preview".to_string(), Value::String(capped));
            }
        }
    }
    out
}

fn estimated_decoded_base64_len(b64: &str) -> usize {
    let trimmed = b64.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let padding = trimmed.bytes().rev().take(2).filter(|&b| b == b'=').count();
    (trimmed.len() / 4)
        .saturating_mul(3)
        .saturating_sub(padding)
}

fn ensure_file_count_budget(count: usize, max_files: usize) -> Result<(), String> {
    if count > max_files {
        return Err(format!(
            "Too many files in WebMCP tool call ({count} > max {max_files})"
        ));
    }
    Ok(())
}

fn take_optional_path_field(
    map: &mut Map<String, Value>,
    key: &str,
) -> Result<Option<String>, String> {
    let Some(val) = map.remove(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(s) = val.as_str() else {
        return Err(format!("WebMCP '{key}' must be a string"));
    };
    if s.contains('\0') {
        return Err(format!("WebMCP '{key}' contains forbidden NUL byte"));
    }
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(Some(trimmed.to_string()))
}

fn take_optional_string_field(
    map: &mut Map<String, Value>,
    key: &str,
) -> Result<Option<String>, String> {
    let Some(val) = map.remove(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(s) = val.as_str() else {
        return Err(format!("WebMCP '{key}' must be a string"));
    };
    if s.is_empty() {
        return Ok(None);
    }
    Ok(Some(s.to_string()))
}

fn peek_non_empty_str(map: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = map.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn resolve_file_spec_value(
    item: &Value,
    label: &str,
    policy: &WebMcpFileResolutionPolicy,
) -> Result<(StagedHostFile, bool), String> {
    if let Some(raw_path) = item.as_str() {
        if raw_path.contains('\0') || raw_path.trim().is_empty() {
            return Err(format!("WebMCP {label} must be a non-empty valid file path"));
        }
        let staged = resolve_host_file_to_staged(raw_path.trim(), None, None, policy)?;
        return Ok((staged, true));
    }
    let Some(obj) = item.as_object() else {
        return Err(format!("WebMCP {label} must be a path string or file object"));
    };
    let path_opt = peek_non_empty_str(obj, &["path", "file_path", "filePath"]);
    let name_opt = peek_non_empty_str(obj, &["file_name", "fileName", "name"]);
    let mime_opt =
        peek_non_empty_str(obj, &["file_mime_type", "fileMimeType", "mime_type", "mimeType"]);
    if let Some(raw_path) = path_opt {
        let staged = resolve_host_file_to_staged(
            &raw_path,
            name_opt.as_deref(),
            mime_opt.as_deref(),
            policy,
        )?;
        return Ok((staged, true));
    }
    let b64_opt = peek_non_empty_str(
        obj,
        &["file_base64", "fileBase64", "content_base64", "base64"],
    );
    let text_opt = obj
        .get("file_text")
        .or_else(|| obj.get("fileText"))
        .or_else(|| obj.get("text"))
        .or_else(|| obj.get("content"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if b64_opt.is_none() && text_opt.is_none() {
        return Err(format!(
            "WebMCP {label} must specify 'path'/'file_path' or inline 'file_text'/'file_base64'"
        ));
    }
    let staged = build_inline_staged(
        name_opt.as_deref(),
        mime_opt.as_deref(),
        b64_opt.as_deref(),
        text_opt,
        policy,
    )?;
    Ok((staged, false))
}

fn resolve_host_file_to_staged(
    raw_path: &str,
    name_override: Option<&str>,
    mime_override: Option<&str>,
    policy: &WebMcpFileResolutionPolicy,
) -> Result<StagedHostFile, String> {
    let canon = validate_and_canonicalize_host_file(raw_path, policy)?;

    let mut file = File::open(&canon)
        .map_err(|e| format!("Failed opening WebMCP file '{raw_path}': {e}"))?;
    let opened_meta = file
        .metadata()
        .map_err(|e| format!("Failed reading metadata for '{raw_path}': {e}"))?;
    if !opened_meta.is_file() {
        return Err(format!("WebMCP file '{raw_path}' is not a regular file"));
    }
    let declared_len = opened_meta.len();
    if declared_len > policy.max_file_bytes {
        return Err(format!(
            "WebMCP file '{raw_path}' size ({declared_len} bytes) exceeds limit ({} bytes)",
            policy.max_file_bytes
        ));
    }

    let raw_name = name_override
        .filter(|s| !s.trim().is_empty())
        .or_else(|| canon.file_name().and_then(|n| n.to_str()))
        .unwrap_or("attachment.bin");
    let file_name = sanitize_webmcp_filename(raw_name, "attachment.bin");
    let mime_type = resolve_mime_type(&file_name, mime_override);
    let text_like = is_text_like_file(&file_name, &mime_type);

    let capture_inline = declared_len <= policy.max_inline_bytes as u64;
    let mut raw_bytes: Vec<u8> = if capture_inline {
        Vec::with_capacity(declared_len as usize)
    } else {
        Vec::new()
    };
    let mut preview_bytes: Vec<u8> = Vec::new();
    let mut hasher = Sha256::new();
    let mut total_read: u64 = 0;
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    let mut still_inline = capture_inline;

    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Failed reading WebMCP file '{raw_path}': {e}"))?;
        if n == 0 {
            break;
        }
        total_read = total_read.saturating_add(n as u64);
        if total_read > policy.max_file_bytes {
            return Err(format!(
                "WebMCP file '{raw_path}' grew past size limit ({} bytes) while reading",
                policy.max_file_bytes
            ));
        }
        let chunk = &buf[..n];
        hasher.update(chunk);
        if still_inline {
            if raw_bytes.len().saturating_add(n) <= policy.max_inline_bytes {
                raw_bytes.extend_from_slice(chunk);
            } else {
                raw_bytes.clear();
                raw_bytes.shrink_to_fit();
                still_inline = false;
            }
        }
        if text_like && preview_bytes.len() < MAX_TEXT_PREVIEW_BYTES + 4 {
            let need = (MAX_TEXT_PREVIEW_BYTES + 4).saturating_sub(preview_bytes.len());
            preview_bytes.extend_from_slice(&chunk[..n.min(need)]);
        }
    }

    let sha256 = hex::encode(hasher.finalize());
    let text_preview = if text_like {
        extract_bounded_utf8_preview(&preview_bytes, MAX_TEXT_PREVIEW_BYTES)
    } else {
        None
    };

    let (encoding, content_base64, inline_content_available) = if still_inline {
        ("base64".to_string(), Some(B64_STD.encode(&raw_bytes)), true)
    } else {
        ("metadata_only".to_string(), None, false)
    };

    let attachment = WebMcpFileAttachment {
        file_name,
        mime_type,
        size_bytes: total_read,
        sha256,
        encoding,
        content_base64,
        text_preview,
        inline_content_available,
    };
    Ok(StagedHostFile::from_opened_file(
        attachment,
        file,
        Some(canon),
    ))
}

fn build_inline_staged(
    name_override: Option<&str>,
    mime_override: Option<&str>,
    b64_opt: Option<&str>,
    text_opt: Option<&str>,
    policy: &WebMcpFileResolutionPolicy,
) -> Result<StagedHostFile, String> {
    let (bytes, default_name, explicit_text) = if let Some(b64_raw) = b64_opt {
        let compact: String = b64_raw.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        if compact.is_empty() {
            return Err("WebMCP inline file_base64 cannot be empty".to_string());
        }
        let est = estimated_decoded_base64_len(&compact);
        if est > policy.max_inline_bytes || est as u64 > policy.max_file_bytes {
            return Err(format!(
                "WebMCP inline file_base64 exceeds inline byte limit ({} bytes)",
                policy.max_inline_bytes.min(policy.max_file_bytes as usize)
            ));
        }
        let decoded = B64_STD
            .decode(compact.as_bytes())
            .map_err(|e| format!("Invalid base64 in WebMCP file_base64: {e}"))?;
        if decoded.len() > policy.max_inline_bytes || decoded.len() as u64 > policy.max_file_bytes {
            return Err(format!(
                "WebMCP inline file_base64 decoded size ({} bytes) exceeds limit",
                decoded.len()
            ));
        }
        (decoded, "attachment.bin", None)
    } else if let Some(text) = text_opt {
        let raw = text.as_bytes().to_vec();
        if raw.len() > policy.max_inline_bytes || raw.len() as u64 > policy.max_file_bytes {
            return Err(format!(
                "WebMCP inline file_text size ({} bytes) exceeds inline limit ({} bytes)",
                raw.len(),
                policy.max_inline_bytes
            ));
        }
        (raw, "document.txt", Some(text))
    } else {
        return Err("WebMCP inline file requires 'file_text' or 'file_base64'".to_string());
    };

    let file_name = sanitize_webmcp_filename(name_override.unwrap_or(default_name), default_name);
    let mime_type = resolve_mime_type(&file_name, mime_override);
    let sha256 = hex::encode(Sha256::digest(&bytes));
    let text_preview = if let Some(t) = explicit_text {
        Some(cap_utf8_bytes(t, MAX_TEXT_PREVIEW_BYTES))
    } else if is_text_like_file(&file_name, &mime_type) {
        extract_bounded_utf8_preview(&bytes, MAX_TEXT_PREVIEW_BYTES)
    } else {
        None
    };

    let attachment = WebMcpFileAttachment {
        file_name,
        mime_type,
        size_bytes: bytes.len() as u64,
        sha256,
        encoding: "base64".to_string(),
        content_base64: Some(B64_STD.encode(&bytes)),
        text_preview,
        inline_content_available: true,
    };
    Ok(StagedHostFile::from_inline(attachment, bytes))
}
